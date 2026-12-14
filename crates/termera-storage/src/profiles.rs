// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU16;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use termera_domain::{
    CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, LocalShellKind,
    LocalePreference, Owner, RequestContext, SecretRef, Store,
};

use crate::{SqliteStore, database::database_error};

pub(crate) const MAX_PROFILES: usize = 512;
const MAX_METADATA_BYTES: usize = 4096;

/// The persisted spelling of a local shell choice. An unknown value falls back
/// to the host default rather than rejecting the whole saved profile.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum StoredShell {
    #[default]
    Default,
    Bash,
    PowerShell,
    Cmd,
}

impl From<LocalShellKind> for StoredShell {
    fn from(shell: LocalShellKind) -> Self {
        match shell {
            LocalShellKind::Default => Self::Default,
            LocalShellKind::Bash => Self::Bash,
            LocalShellKind::PowerShell => Self::PowerShell,
            LocalShellKind::Cmd => Self::Cmd,
        }
    }
}

impl From<StoredShell> for LocalShellKind {
    fn from(shell: StoredShell) -> Self {
        match shell {
            StoredShell::Default => Self::Default,
            StoredShell::Bash => Self::Bash,
            StoredShell::PowerShell => Self::PowerShell,
            StoredShell::Cmd => Self::Cmd,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileMetadata {
    name: String,
    target: Target,
    /// Added after the first schema. Older documents decode with no organization.
    #[serde(default, skip_serializing_if = "Organization::is_empty")]
    organization: Organization,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Organization {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    favorite: bool,
}

const fn is_false(value: &bool) -> bool {
    !*value
}

impl Organization {
    pub(crate) fn is_empty(&self) -> bool {
        self.group.is_none() && self.tags.is_empty() && !self.favorite
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "snake_case", deny_unknown_fields)]
enum Target {
    #[serde(rename = "local_shell")]
    LocalShell {
        #[serde(default)]
        shell: StoredShell,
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
    Rdp {
        host: String,
        port: NonZeroU16,
        username: String,
        domain: String,
    },
    Spice {
        host: String,
        port: NonZeroU16,
    },
    X11 {
        host: String,
        port: NonZeroU16,
        username: Option<String>,
    },
    #[serde(rename = "ftp")]
    Ftp {
        host: String,
        port: NonZeroU16,
        username: String,
        explicit_tls: bool,
    },
    #[serde(rename = "webdav")]
    WebDav {
        url: String,
        username: String,
    },
    #[serde(rename = "s3")]
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        prefix: String,
        access_key: String,
    },
}

impl ProfileMetadata {
    pub(crate) fn from_profile(profile: &ConnectionProfile) -> Self {
        let target = match profile.target() {
            ConnectionTarget::LocalShell { shell } => Target::LocalShell {
                shell: StoredShell::from(*shell),
            },
            ConnectionTarget::Ssh {
                host,
                port,
                username,
            } => Target::Ssh {
                host: host.clone(),
                port: *port,
                username: username.clone(),
            },
            ConnectionTarget::Vnc { host, port } => Target::Vnc {
                host: host.clone(),
                port: *port,
            },
            ConnectionTarget::Rdp {
                host,
                port,
                username,
                domain,
            } => Target::Rdp {
                host: host.clone(),
                port: *port,
                username: username.clone(),
                domain: domain.clone(),
            },
            ConnectionTarget::Spice { host, port } => Target::Spice {
                host: host.clone(),
                port: *port,
            },
            ConnectionTarget::X11 {
                host,
                port,
                username,
            } => Target::X11 {
                host: host.clone(),
                port: *port,
                username: username.clone(),
            },
            ConnectionTarget::Ftp {
                host,
                port,
                username,
                explicit_tls,
            } => Target::Ftp {
                host: host.clone(),
                port: *port,
                username: username.clone(),
                explicit_tls: *explicit_tls,
            },
            ConnectionTarget::WebDav { url, username } => Target::WebDav {
                url: url.clone(),
                username: username.clone(),
            },
            ConnectionTarget::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                access_key,
            } => Target::S3 {
                endpoint: endpoint.clone(),
                region: region.clone(),
                bucket: bucket.clone(),
                prefix: prefix.clone(),
                access_key: access_key.clone(),
            },
        };
        Self {
            name: profile.name().to_owned(),
            target,
            organization: Organization {
                group: profile.organization().group().map(str::to_owned),
                tags: profile.organization().tags().to_vec(),
                favorite: profile.organization().favorite(),
            },
        }
    }

    pub(crate) fn into_profile(
        self,
        id: ConnectionId,
        credential: Option<SecretRef>,
    ) -> Result<ConnectionProfile, Error> {
        let target = match self.target {
            Target::LocalShell { shell } => ConnectionTarget::LocalShell {
                shell: shell.into(),
            },
            Target::Ssh {
                host,
                port,
                username,
            } => ConnectionTarget::Ssh {
                host,
                port,
                username,
            },
            Target::Vnc { host, port } => ConnectionTarget::Vnc { host, port },
            Target::Rdp {
                host,
                port,
                username,
                domain,
            } => ConnectionTarget::Rdp {
                host,
                port,
                username,
                domain,
            },
            Target::Spice { host, port } => ConnectionTarget::Spice { host, port },
            Target::X11 {
                host,
                port,
                username,
            } => ConnectionTarget::X11 {
                host,
                port,
                username,
            },
            Target::Ftp {
                host,
                port,
                username,
                explicit_tls,
            } => ConnectionTarget::Ftp {
                host,
                port,
                username,
                explicit_tls,
            },
            Target::WebDav { url, username } => ConnectionTarget::WebDav { url, username },
            Target::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                access_key,
            } => ConnectionTarget::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                access_key,
            },
        };
        let organization = termera_domain::ConnectionOrganization::with_favorite(
            self.organization.group,
            self.organization.tags,
            self.organization.favorite,
        )
        .map_err(|_| Error::Internal)?;
        ConnectionProfile::new_with_organization(id, self.name, target, credential, organization)
            .map_err(|_| Error::Internal)
    }
}

impl Store for SqliteStore {
    fn list_connections<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ConnectionProfile>> {
        Box::pin(self.read(request, connections))
    }

    fn connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ConnectionProfile> {
        Box::pin(self.read(request, move |db, owner| connection(db, owner, id)))
    }

    fn save_connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: ConnectionProfile,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(self.write(request, move |db, owner| {
            save_connection(db, owner, &profile)
        }))
    }

    fn delete_connection<'a>(
        &'a self,
        request: RequestContext<'a>,
        id: ConnectionId,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(self.write(request, move |db, owner| {
            let changed = db
                .execute(
                    "DELETE FROM connection_profiles WHERE tenant = ?1 AND user = ?2 AND id = ?3",
                    params![
                        owner.tenant_id.to_string(),
                        owner.user_id.to_string(),
                        id.to_string()
                    ],
                )
                .map_err(database_error)?;
            if changed == 0 {
                return Err(Error::NotFound);
            }
            Ok(())
        }))
    }

    fn locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, LocalePreference> {
        Box::pin(self.read(request, locale))
    }

    fn save_locale_preference<'a>(
        &'a self,
        request: RequestContext<'a>,
        preference: LocalePreference,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(self.write(request, move |db, owner| {
            save_locale(db, owner, &preference)
        }))
    }
}

pub(crate) fn connections(db: &Connection, owner: Owner) -> Result<Vec<ConnectionProfile>, Error> {
    let mut stmt = db
        .prepare(
            "SELECT id, metadata, credential_ref FROM connection_profiles
                  WHERE tenant = ?1 AND user = ?2 ORDER BY id LIMIT ?3",
        )
        .map_err(database_error)?;
    let rows = stmt
        .query_map(
            params![
                owner.tenant_id.to_string(),
                owner.user_id.to_string(),
                (MAX_PROFILES + 1) as i64
            ],
            profile_row,
        )
        .map_err(database_error)?;
    let profiles = rows
        .map(|row| read_profile(row.map_err(database_error)?))
        .collect::<Result<Vec<_>, _>>()?;
    if profiles.len() > MAX_PROFILES {
        return Err(Error::ResourceExhausted);
    }
    Ok(profiles)
}

fn connection(db: &Connection, owner: Owner, id: ConnectionId) -> Result<ConnectionProfile, Error> {
    let row = db
        .query_row(
            "SELECT id, metadata, credential_ref FROM connection_profiles
             WHERE tenant = ?1 AND user = ?2 AND id = ?3",
            params![
                owner.tenant_id.to_string(),
                owner.user_id.to_string(),
                id.to_string()
            ],
            profile_row,
        )
        .map_err(database_error)?;
    read_profile(row)
}

fn profile_row(row: &Row<'_>) -> rusqlite::Result<(String, String, Option<String>)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

fn read_profile(row: (String, String, Option<String>)) -> Result<ConnectionProfile, Error> {
    let (id, metadata, reference) = row;
    let id = id.parse().map_err(|_| Error::Internal)?;
    let credential = reference
        .map(|value| value.parse().map_err(|_| Error::Internal))
        .transpose()?;
    serde_json::from_str::<ProfileMetadata>(&metadata)
        .map_err(|_| Error::Internal)?
        .into_profile(id, credential)
        .map_err(|_| Error::Internal)
}

pub(crate) fn save_connection(
    db: &Connection,
    owner: Owner,
    profile: &ConnectionProfile,
) -> Result<(), Error> {
    let tenant = owner.tenant_id.to_string();
    let user = owner.user_id.to_string();
    let id = profile.id().to_string();
    let metadata = serde_json::to_string(&ProfileMetadata::from_profile(profile))
        .map_err(|_| Error::Internal)?;
    if metadata.len() > MAX_METADATA_BYTES {
        return Err(Error::InvalidInput);
    }
    let changed = db
        .execute(
            "INSERT INTO connection_profiles (tenant, user, id, metadata, credential_ref)
             SELECT ?1, ?2, ?3, ?4, ?5
             WHERE (SELECT count(*) FROM connection_profiles WHERE tenant = ?1 AND user = ?2) < ?6
                OR EXISTS (SELECT 1 FROM connection_profiles WHERE tenant = ?1 AND user = ?2 AND id = ?3)
             ON CONFLICT (tenant, user, id) DO UPDATE
             SET metadata = excluded.metadata, credential_ref = excluded.credential_ref",
            params![tenant, user, id, metadata, profile.credential().map(|id| id.to_string()), MAX_PROFILES as i64],
        )
        .map_err(database_error)?;
    if changed == 0 {
        return Err(Error::ResourceExhausted);
    }
    Ok(())
}

pub(crate) fn locale(db: &Connection, owner: Owner) -> Result<LocalePreference, Error> {
    let tag: Option<String> = db
        .query_row(
            "SELECT locale FROM preferences WHERE tenant = ?1 AND user = ?2",
            params![owner.tenant_id.to_string(), owner.user_id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(database_error)?;
    tag.map(|tag| LocalePreference::explicit(&tag).map_err(|_| Error::Internal))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(crate) fn save_locale(
    db: &Connection,
    owner: Owner,
    preference: &LocalePreference,
) -> Result<(), Error> {
    let tenant = owner.tenant_id.to_string();
    let user = owner.user_id.to_string();
    match preference.tag() {
        Some(tag) => db.execute(
            "INSERT INTO preferences (tenant, user, locale) VALUES (?1, ?2, ?3)
             ON CONFLICT (tenant, user) DO UPDATE SET locale = excluded.locale",
            params![tenant, user, tag],
        ),
        None => db.execute(
            "DELETE FROM preferences WHERE tenant = ?1 AND user = ?2",
            params![tenant, user],
        ),
    }
    .map_err(database_error)?;
    Ok(())
}

pub(crate) fn connection_exists(
    db: &Connection,
    owner: Owner,
    id: ConnectionId,
) -> Result<bool, Error> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM connection_profiles WHERE tenant = ?1 AND user = ?2 AND id = ?3)",
        params![owner.tenant_id.to_string(), owner.user_id.to_string(), id.to_string()],
        |row| row.get(0),
    )
    .map_err(database_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile_with(name: &str, group: Option<&str>, tags: &[&str]) -> ConnectionProfile {
        let organization = termera_domain::ConnectionOrganization::new(
            group.map(str::to_owned),
            tags.iter().map(|tag| (*tag).to_owned()).collect(),
        )
        .unwrap();
        ConnectionProfile::new_with_organization(
            ConnectionId::new(7).unwrap(),
            name.to_owned(),
            ConnectionTarget::Ssh {
                host: "host.example".into(),
                port: NonZeroU16::new(22).unwrap(),
                username: Some("deploy".into()),
            },
            None,
            organization,
        )
        .unwrap()
    }

    #[test]
    fn organization_round_trips_and_stays_bounded() {
        let profile = profile_with("prod", Some("Production"), &["web", "eu"]);
        let metadata = ProfileMetadata::from_profile(&profile);
        let json = serde_json::to_string(&metadata).unwrap();
        let decoded: ProfileMetadata = serde_json::from_str(&json).unwrap();
        let restored = decoded.into_profile(profile.id(), None).unwrap();
        assert_eq!(restored.organization().group(), Some("Production"));
        assert_eq!(restored.organization().tags(), ["web", "eu"]);
        assert!(!restored.organization().favorite());
        assert!(json.contains("Production"));
    }

    #[test]
    fn documents_without_organization_still_decode() {
        let legacy =
            r#"{"name":"old","target":{"protocol":"ssh","host":"h","port":22,"username":null}}"#;
        let decoded: ProfileMetadata = serde_json::from_str(legacy).unwrap();
        let profile = decoded
            .into_profile(ConnectionId::new(9).unwrap(), None)
            .unwrap();
        assert_eq!(profile.organization().group(), None);
        assert!(profile.organization().tags().is_empty());
        assert!(!profile.organization().favorite());
    }

    #[test]
    fn local_shell_choice_round_trips_and_legacy_rows_default() {
        for shell in [
            LocalShellKind::Default,
            LocalShellKind::Bash,
            LocalShellKind::PowerShell,
            LocalShellKind::Cmd,
        ] {
            let profile = ConnectionProfile::new(
                ConnectionId::new(3).unwrap(),
                "Local".into(),
                ConnectionTarget::LocalShell { shell },
                None,
            )
            .unwrap();
            let json = serde_json::to_string(&ProfileMetadata::from_profile(&profile)).unwrap();
            let restored: ProfileMetadata = serde_json::from_str(&json).unwrap();
            assert_eq!(
                restored.into_profile(profile.id(), None).unwrap().target(),
                &ConnectionTarget::LocalShell { shell }
            );
        }
        // A profile saved before shells were selectable has no `shell` field.
        let legacy = r#"{"name":"old","target":{"protocol":"local_shell"}}"#;
        let decoded: ProfileMetadata = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            decoded
                .into_profile(ConnectionId::new(4).unwrap(), None)
                .unwrap()
                .target(),
            &ConnectionTarget::LocalShell {
                shell: LocalShellKind::Default
            }
        );
    }

    #[test]
    fn organization_rejects_control_characters_and_excess_entries() {
        assert!(
            termera_domain::ConnectionOrganization::new(Some("bad\nname".into()), Vec::new())
                .is_err()
        );
        let too_many: Vec<String> = (0..=termera_domain::ConnectionOrganization::MAX_TAGS)
            .map(|index| format!("t{index}"))
            .collect();
        assert!(termera_domain::ConnectionOrganization::new(None, too_many).is_err());
    }
}
