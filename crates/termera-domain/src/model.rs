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

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionTarget {
    LocalShell,
    Ssh {
        host: String,
        port: NonZeroU16,
        username: Option<String>,
    },
    Vnc {
        host: String,
        port: NonZeroU16,
    },
}

/// Saved metadata for a connection. Credentials are referenced by ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectionProfile {
    id: ConnectionId,
    name: String,
    target: ConnectionTarget,
    credential: Option<SecretRef>,
}

impl ConnectionProfile {
    pub fn new(
        id: ConnectionId,
        name: String,
        target: ConnectionTarget,
        credential: Option<SecretRef>,
    ) -> Result<Self, Error> {
        if !valid_label(&name) {
            return Err(Error::InvalidInput);
        }
        let valid_target = match &target {
            ConnectionTarget::LocalShell => true,
            ConnectionTarget::Ssh { host, username, .. } => {
                valid_host(host) && username.as_deref().is_none_or(valid_label)
            }
            ConnectionTarget::Vnc { host, .. } => valid_host(host),
        };
        if !valid_target {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            id,
            name,
            target,
            credential,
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
            ConnectionProfile::new(id, " \n".into(), ConnectionTarget::LocalShell, None),
            Err(Error::InvalidInput)
        );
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
