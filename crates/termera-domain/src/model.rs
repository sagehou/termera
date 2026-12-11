// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fmt,
    net::Ipv6Addr,
    num::{NonZeroU16, NonZeroU64},
};

use crate::{ConnectionId, SecretRef, SessionId, TenantId, UserId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidInput,
    NotFound,
    Conflict,
    SourceChanged,
    OutcomeUnknown,
    PermissionDenied,
    AuthenticationFailed,
    SshHostUnknown,
    SshHostKeyChanged,
    Unsupported,
    Cancelled,
    DeadlineExceeded,
    Unavailable,
    ResourceExhausted,
    Internal,
}

impl Error {
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::SourceChanged => "source_changed",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::PermissionDenied => "permission_denied",
            Self::AuthenticationFailed => "authentication_failed",
            Self::SshHostUnknown => "ssh_host_unknown",
            Self::SshHostKeyChanged => "ssh_host_key_changed",
            Self::Unsupported => "unsupported",
            Self::Cancelled => "cancelled",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::Unavailable => "unavailable",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for Error {}

/// The tenant and user that own a resource.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Owner {
    pub tenant_id: TenantId,
    pub user_id: UserId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    Terminal,
    FileTransfer,
    RemoteDesktop,
}

/// A saved endpoint. Secret material is never part of a target; it is supplied
/// through the owner-scoped secret store or typed when the connection opens.
/// The local shell to start. `Default` follows the host: PowerShell on
/// Windows, bash on macOS and Linux.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LocalShellKind {
    #[default]
    Default,
    Bash,
    PowerShell,
    Cmd,
}

impl LocalShellKind {
    /// Whether this shell can run on the current host. `Default` always can,
    /// because it resolves to the platform's own shell.
    pub const fn available(self) -> bool {
        match self {
            Self::Default => true,
            Self::Bash => cfg!(not(windows)),
            Self::PowerShell | Self::Cmd => cfg!(windows),
        }
    }

    /// The shell this host starts when the profile does not name one.
    pub const fn platform_default() -> Self {
        if cfg!(windows) {
            Self::PowerShell
        } else {
            Self::Bash
        }
    }

    /// Resolve `Default` to the host's shell.
    pub const fn resolved(self) -> Self {
        match self {
            Self::Default => Self::platform_default(),
            named => named,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionTarget {
    /// A local shell; `shell` selects the program or the host default.
    LocalShell {
        shell: LocalShellKind,
    },
    Ssh {
        host: String,
        port: NonZeroU16,
        username: Option<String>,
    },
    Vnc {
        host: String,
        port: NonZeroU16,
    },
    /// An RDP endpoint. The credentials are held by the owner-scoped secret store.
    Rdp {
        host: String,
        port: NonZeroU16,
        username: String,
        domain: String,
    },
    /// A SPICE endpoint. The credentials are held by the owner-scoped secret store.
    Spice {
        host: String,
        port: NonZeroU16,
    },
    /// An SSH endpoint with X11 forwarding enabled. The SSH credentials are
    /// held by the owner-scoped secret store.
    X11 {
        host: String,
        port: NonZeroU16,
        username: Option<String>,
    },
    /// An FTP endpoint. Clear-text FTP is stored explicitly; explicit FTPS is the default.
    Ftp {
        host: String,
        port: NonZeroU16,
        username: String,
        explicit_tls: bool,
    },
    /// An HTTP(S) WebDAV collection. Credentials are only sent over HTTPS.
    WebDav {
        url: String,
        username: String,
    },
    /// An S3-compatible bucket prefix addressed with Signature Version 4.
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        prefix: String,
        access_key: String,
    },
}

impl ConnectionTarget {
    /// Whether the native Files workspace can browse this saved endpoint.
    pub const fn supports_files(&self) -> bool {
        matches!(
            self,
            Self::Ssh { .. } | Self::Ftp { .. } | Self::WebDav { .. } | Self::S3 { .. }
        )
    }
}

/// Optional organization metadata for a saved connection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnectionOrganization {
    group: Option<String>,
    tags: Vec<String>,
    favorite: bool,
}

impl ConnectionOrganization {
    /// Largest accepted group name.
    pub const MAX_GROUP_CHARS: usize = 64;
    /// Largest accepted number of tags.
    pub const MAX_TAGS: usize = 8;
    /// Largest accepted tag length.
    pub const MAX_TAG_CHARS: usize = 32;

    pub fn new(group: Option<String>, tags: Vec<String>) -> Result<Self, Error> {
        Self::with_favorite(group, tags, false)
    }

    pub fn with_favorite(
        group: Option<String>,
        tags: Vec<String>,
        favorite: bool,
    ) -> Result<Self, Error> {
        let group = group
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if let Some(group) = &group
            && (group.chars().count() > Self::MAX_GROUP_CHARS
                || group.chars().any(char::is_control))
        {
            return Err(Error::InvalidInput);
        }
        if tags.len() > Self::MAX_TAGS {
            return Err(Error::InvalidInput);
        }
        let mut cleaned = Vec::with_capacity(tags.len());
        for tag in tags {
            let tag = tag.trim().to_owned();
            if tag.is_empty() {
                continue;
            }
            if tag.chars().count() > Self::MAX_TAG_CHARS || tag.chars().any(char::is_control) {
                return Err(Error::InvalidInput);
            }
            if !cleaned.contains(&tag) {
                cleaned.push(tag);
            }
        }
        Ok(Self {
            group,
            tags: cleaned,
            favorite,
        })
    }

    pub fn group(&self) -> Option<&str> {
        self.group.as_deref()
    }

    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    pub const fn favorite(&self) -> bool {
        self.favorite
    }

    pub const fn with_favorite_flag(mut self, favorite: bool) -> Self {
        self.favorite = favorite;
        self
    }
}

/// Saved metadata for a connection. Credentials are referenced by ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectionProfile {
    id: ConnectionId,
    name: String,
    target: ConnectionTarget,
    credential: Option<SecretRef>,
    organization: ConnectionOrganization,
}

impl ConnectionProfile {
    pub fn new(
        id: ConnectionId,
        name: String,
        target: ConnectionTarget,
        credential: Option<SecretRef>,
    ) -> Result<Self, Error> {
        Self::new_with_organization(
            id,
            name,
            target,
            credential,
            ConnectionOrganization::default(),
        )
    }

    pub fn new_with_organization(
        id: ConnectionId,
        name: String,
        target: ConnectionTarget,
        credential: Option<SecretRef>,
        organization: ConnectionOrganization,
    ) -> Result<Self, Error> {
        if !valid_label(&name) || !valid_target(&target) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            id,
            name,
            target,
            credential,
            organization,
        })
    }

    pub const fn id(&self) -> ConnectionId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn target(&self) -> &ConnectionTarget {
        &self.target
    }

    pub const fn credential(&self) -> Option<SecretRef> {
        self.credential
    }

    pub const fn organization(&self) -> &ConnectionOrganization {
        &self.organization
    }

    pub fn with_organization(mut self, organization: ConnectionOrganization) -> Self {
        self.organization = organization;
        self
    }
}

fn valid_label(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

pub(crate) fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        && !host.contains(['@', '/', '?', '#', '\\'])
        && (!host.contains(':') || host.parse::<Ipv6Addr>().is_ok())
}

fn valid_target(target: &ConnectionTarget) -> bool {
    match target {
        ConnectionTarget::LocalShell { .. } => true,
        ConnectionTarget::Ssh { host, username, .. } => {
            valid_host(host) && username.as_deref().is_none_or(valid_label)
        }
        ConnectionTarget::Vnc { host, .. } => valid_host(host),
        ConnectionTarget::Rdp {
            host,
            username,
            domain,
            ..
        } => valid_host(host) && valid_account(username, false) && valid_rdp_domain(domain),
        ConnectionTarget::Spice { host, .. } => valid_host(host),
        ConnectionTarget::X11 { host, username, .. } => {
            valid_host(host) && username.as_deref().is_none_or(valid_label)
        }
        ConnectionTarget::Ftp { host, username, .. } => {
            valid_host(host) && valid_account(username, false)
        }
        ConnectionTarget::WebDav { url, username } => {
            valid_http_collection(url) && (username.is_empty() || valid_account(username, true))
        }
        ConnectionTarget::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
        } => {
            valid_https_origin(endpoint)
                && valid_region(region)
                && valid_bucket(bucket)
                && valid_prefix(prefix)
                && valid_access_key(access_key)
        }
    }
}

/// An account name is sent on one protocol line, so control characters are rejected.
fn valid_account(name: &str, forbid_colon: bool) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && !name.chars().any(char::is_control)
        && !(forbid_colon && name.contains(':'))
}

/// An RDP domain is optional but must fit on one protocol field.
fn valid_rdp_domain(domain: &str) -> bool {
    domain.len() <= 255 && !domain.chars().any(char::is_control)
}

/// Accept a host with an optional port, using the same rules as a bare host.
fn valid_authority(authority: &str) -> bool {
    if authority.is_empty()
        || authority
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || authority.contains(['@', '/', '\\', '?', '#'])
    {
        return false;
    }
    let valid_port = |port: &str| port.parse::<NonZeroU16>().is_ok();
    if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, suffix)) = bracketed.split_once(']') else {
            return false;
        };
        return host.parse::<Ipv6Addr>().is_ok()
            && match suffix.strip_prefix(':') {
                Some(port) => valid_port(port),
                None => suffix.is_empty(),
            };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => valid_port(port) && valid_host(host),
        None => valid_host(authority),
    }
}

/// An HTTP(S) WebDAV collection: a scheme, an authority and an optional path.
fn valid_http_collection(url: &str) -> bool {
    const MAX_URL_BYTES: usize = 2048;
    if url.len() >= MAX_URL_BYTES
        || url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return false;
    }
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let boundary = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(boundary);
    valid_authority(authority)
        && !path.contains(['?', '#', '\\'])
        && !path.split('/').any(|segment| matches!(segment, "." | ".."))
}

/// An HTTPS origin without a path, query, fragment or user info.
fn valid_https_origin(endpoint: &str) -> bool {
    const MAX_ENDPOINT_BYTES: usize = 2048;
    if endpoint.len() >= MAX_ENDPOINT_BYTES
        || endpoint
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return false;
    }
    let Some(authority) = endpoint.strip_prefix("https://") else {
        return false;
    };
    valid_authority(authority.strip_suffix('/').unwrap_or(authority))
}

fn valid_region(region: &str) -> bool {
    !region.is_empty()
        && region.len() <= 64
        && region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_bucket(bucket: &str) -> bool {
    !bucket.is_empty()
        && bucket.len() <= 63
        && bucket != "."
        && bucket != ".."
        && !bucket.starts_with(['.', '-'])
        && !bucket.ends_with(['.', '-'])
        && bucket
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn valid_prefix(prefix: &str) -> bool {
    if prefix.len() >= 1024 || prefix.chars().any(char::is_control) {
        return false;
    }
    let value = prefix.strip_prefix('/').unwrap_or(prefix);
    let value = value.strip_suffix('/').unwrap_or(value);
    value.is_empty()
        || value
            .split('/')
            .all(|segment| !segment.is_empty() && !matches!(segment, "." | ".."))
}

fn valid_access_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && !key
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

/// A saved locale override. The default leaves locale selection to the client environment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalePreference(Option<String>);

impl LocalePreference {
    /// Store a tag with language-tag syntax. Locale resolution and canonicalization
    /// belong to the locale service.
    pub fn explicit(tag: &str) -> Result<Self, Error> {
        let mut subtags = tag.split('-');
        let language = subtags.next().unwrap_or_default();
        if tag.len() > 255
            || !(1..=8).contains(&language.len())
            || !language.bytes().all(|byte| byte.is_ascii_alphabetic())
            || !subtags.all(|subtag| {
                (1..=8).contains(&subtag.len())
                    && subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self(Some(tag.to_owned())))
    }

    pub fn tag(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionState {
    Created,
    Connecting,
    Active,
    Reconnecting,
    Closing,
    Closed,
    Failed(Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionStart {
    pub id: SessionId,
    pub state: SessionState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Session {
    pub id: SessionId,
    pub owner: Owner,
    pub connection_id: ConnectionId,
    pub capability: Capability,
    pub state: SessionState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionEvent {
    pub owner: Owner,
    pub session_id: SessionId,
    pub sequence: NonZeroU64,
    pub state: SessionState,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_names_and_bare_hosts_are_validated() {
        let id = ConnectionId::new(1).unwrap();
        let port = NonZeroU16::new(22).unwrap();
        for host in ["host.example", "127.0.0.1", "2001:db8::1"] {
            let profile = ConnectionProfile::new(
                id,
                "测试连接".into(),
                ConnectionTarget::Ssh {
                    host: host.into(),
                    port,
                    username: None,
                },
                None,
            )
            .unwrap();
            assert_eq!(profile.name(), "测试连接");
        }
        for host in [
            "",
            "host name",
            "ssh://example.invalid",
            "user@host",
            "host:22",
        ] {
            assert_eq!(
                ConnectionProfile::new(
                    id,
                    "Host".into(),
                    ConnectionTarget::Vnc {
                        host: host.into(),
                        port
                    },
                    None
                ),
                Err(Error::InvalidInput)
            );
        }
        assert_eq!(
            ConnectionProfile::new(
                id,
                " \n".into(),
                ConnectionTarget::LocalShell {
                    shell: LocalShellKind::Default
                },
                None
            ),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn local_shell_default_follows_the_host() {
        assert_eq!(
            LocalShellKind::Default.resolved(),
            LocalShellKind::platform_default()
        );
        let expected = if cfg!(windows) {
            LocalShellKind::PowerShell
        } else {
            LocalShellKind::Bash
        };
        assert_eq!(LocalShellKind::platform_default(), expected);
        // Only the host's own shells are offered, so no row can start a shell
        // the platform cannot run.
        assert_eq!(
            LocalShellKind::Cmd.available(),
            LocalShellKind::PowerShell.available()
        );
        // Default is offered on every host so the first menu entry is a real
        // choice, not a silently rewritten shell.
        assert!(LocalShellKind::Default.available());
        assert!(LocalShellKind::Default.resolved().available());
        if cfg!(windows) {
            assert!(!LocalShellKind::Bash.available());
        } else {
            assert!(!LocalShellKind::Cmd.available());
        }
    }

    #[test]
    fn remote_file_endpoints_reject_ambiguous_or_unsafe_metadata() {
        let id = ConnectionId::new(1).unwrap();
        let ftp = |host: &str, username: &str| ConnectionTarget::Ftp {
            host: host.into(),
            port: NonZeroU16::new(21).unwrap(),
            username: username.into(),
            explicit_tls: true,
        };
        assert!(ConnectionProfile::new(id, "FTP".into(), ftp("ftp.example", "user"), None).is_ok());
        for (host, username) in [("", "user"), ("ftp example", "user"), ("ftp.example", "")] {
            assert_eq!(
                ConnectionProfile::new(id, "FTP".into(), ftp(host, username), None),
                Err(Error::InvalidInput)
            );
        }

        let webdav = |url: &str, username: &str| ConnectionTarget::WebDav {
            url: url.into(),
            username: username.into(),
        };
        for url in [
            "https://dav.example",
            "https://dav.example:8443/remote.php/dav/files/me/",
            "http://127.0.0.1:8080/dav",
        ] {
            assert!(ConnectionProfile::new(id, "Dav".into(), webdav(url, "me"), None).is_ok());
        }
        assert!(ConnectionProfile::new(id, "Dav".into(), webdav("http://dav", ""), None).is_ok());
        for url in [
            "",
            "ftp://dav.example",
            "https://",
            "https://user@dav.example/dav",
            "https://dav.example/dav?query=1",
            "https://dav.example/../etc",
            "https://dav example/dav",
            "https://dav.example/a b",
        ] {
            assert_eq!(
                ConnectionProfile::new(id, "Dav".into(), webdav(url, "me"), None),
                Err(Error::InvalidInput),
                "{url}"
            );
        }
        assert_eq!(
            ConnectionProfile::new(
                id,
                "Dav".into(),
                webdav("https://dav.example", "user:name"),
                None
            ),
            Err(Error::InvalidInput)
        );

        let s3 = |endpoint: &str, region: &str, bucket: &str, prefix: &str, key: &str| {
            ConnectionTarget::S3 {
                endpoint: endpoint.into(),
                region: region.into(),
                bucket: bucket.into(),
                prefix: prefix.into(),
                access_key: key.into(),
            }
        };
        for (endpoint, prefix) in [
            ("https://s3.example", ""),
            ("https://s3.example:9000", "logs/2026"),
            ("https://[2001:db8::1]:9000/", "logs"),
        ] {
            assert!(
                ConnectionProfile::new(
                    id,
                    "S3".into(),
                    s3(endpoint, "us-east-1", "bucket", prefix, "key"),
                    None
                )
                .is_ok(),
                "{endpoint}"
            );
        }
        for (endpoint, region, bucket, prefix, key) in [
            ("http://s3.example", "us-east-1", "bucket", "", "key"),
            ("https://s3.example/path", "us-east-1", "bucket", "", "key"),
            ("https://s3.example", "", "bucket", "", "key"),
            ("https://s3.example", "us east", "bucket", "", "key"),
            ("https://s3.example", "us-east-1", "", "", "key"),
            ("https://s3.example", "us-east-1", "bucket", "../x", "key"),
            ("https://s3.example", "us-east-1", "bucket", "", ""),
        ] {
            assert_eq!(
                ConnectionProfile::new(
                    id,
                    "S3".into(),
                    s3(endpoint, region, bucket, prefix, key),
                    None
                ),
                Err(Error::InvalidInput)
            );
        }
    }

    #[test]
    fn desktop_endpoints_validate_hosts_accounts_and_domains() {
        let id = ConnectionId::new(1).unwrap();
        let port = NonZeroU16::new(3389).unwrap();
        let rdp = |host: &str, username: &str, domain: &str| ConnectionTarget::Rdp {
            host: host.into(),
            port,
            username: username.into(),
            domain: domain.into(),
        };
        for (host, username, domain) in [
            ("rdp.example", "operator", ""),
            ("2001:db8::7", "operator", "EXAMPLE"),
            ("127.0.0.1", "operator", "example.test"),
        ] {
            assert!(
                ConnectionProfile::new(id, "RDP".into(), rdp(host, username, domain), None).is_ok(),
                "{host} {username} {domain}"
            );
        }
        for (host, username, domain) in [
            ("", "operator", ""),
            ("rdp example", "operator", ""),
            ("rdp.example", "", ""),
            ("rdp.example", "operator", "bad\ndomain"),
        ] {
            assert_eq!(
                ConnectionProfile::new(id, "RDP".into(), rdp(host, username, domain), None),
                Err(Error::InvalidInput)
            );
        }

        assert!(
            ConnectionProfile::new(
                id,
                "SPICE".into(),
                ConnectionTarget::Spice {
                    host: "spice.example".into(),
                    port: NonZeroU16::new(5930).unwrap(),
                },
                None,
            )
            .is_ok()
        );
        assert_eq!(
            ConnectionProfile::new(
                id,
                "SPICE".into(),
                ConnectionTarget::Spice {
                    host: "spice.example/path".into(),
                    port: NonZeroU16::new(5930).unwrap(),
                },
                None,
            ),
            Err(Error::InvalidInput)
        );
        for username in [None, Some("operator".to_owned())] {
            assert!(
                ConnectionProfile::new(
                    id,
                    "X11".into(),
                    ConnectionTarget::X11 {
                        host: "ssh.example".into(),
                        port: NonZeroU16::new(22).unwrap(),
                        username,
                    },
                    None,
                )
                .is_ok()
            );
        }
        assert_eq!(
            ConnectionProfile::new(
                id,
                "X11".into(),
                ConnectionTarget::X11 {
                    host: "ssh.example".into(),
                    port: NonZeroU16::new(22).unwrap(),
                    username: Some("bad\nuser".into()),
                },
                None,
            ),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn only_browsable_endpoints_offer_the_files_workspace() {
        let port = NonZeroU16::new(22).unwrap();
        let browsable = [
            ConnectionTarget::Ssh {
                host: "host.example".into(),
                port,
                username: None,
            },
            ConnectionTarget::Ftp {
                host: "host.example".into(),
                port: NonZeroU16::new(21).unwrap(),
                username: "user".into(),
                explicit_tls: true,
            },
            ConnectionTarget::WebDav {
                url: "https://dav.example".into(),
                username: String::new(),
            },
            ConnectionTarget::S3 {
                endpoint: "https://s3.example".into(),
                region: "us-east-1".into(),
                bucket: "bucket".into(),
                prefix: String::new(),
                access_key: "key".into(),
            },
        ];
        assert!(browsable.iter().all(ConnectionTarget::supports_files));
        assert!(
            !ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default
            }
            .supports_files()
        );
        assert!(
            !ConnectionTarget::Vnc {
                host: "host.example".into(),
                port,
            }
            .supports_files()
        );
        for target in [
            ConnectionTarget::Rdp {
                host: "host.example".into(),
                port,
                username: "operator".into(),
                domain: String::new(),
            },
            ConnectionTarget::Spice {
                host: "host.example".into(),
                port,
            },
            ConnectionTarget::X11 {
                host: "host.example".into(),
                port,
                username: None,
            },
        ] {
            assert!(!target.supports_files());
        }
    }

    #[test]
    fn locale_preference_retains_explicit_tags_and_distinguishes_environment_default() {
        assert_eq!(LocalePreference::default().tag(), None);
        for tag in ["en", "zh-Hant", "pt-BR", "es-419", "en-US-u-ca-iso8601"] {
            assert_eq!(LocalePreference::explicit(tag).unwrap().tag(), Some(tag));
        }
        for invalid in ["", " zh-Hant", "zh_Hant", "en--US", "12-US", "中文"] {
            assert_eq!(
                LocalePreference::explicit(invalid),
                Err(Error::InvalidInput)
            );
        }
    }
}
