// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use termera_domain::{ConnectionId, Error, LocalePreference, Owner, RequestContext};
use termera_security::Passphrase;
use termera_settings::SettingsDocument;

use crate::{
    SavedWorkspace, SqliteStore,
    profiles::{self, MAX_PROFILES, ProfileMetadata},
    settings,
    workspace::{self, MAX_WORKSPACES, WorkspaceRecord},
};

const FORMAT: &str = "termera-configuration";
const VERSION: u32 = 2;
const LEGACY_VERSION: u32 = 1;
const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    format: String,
    version: u32,
    connections: Vec<ProfileRecord>,
    locale: Option<String>,
    #[serde(default)]
    settings: Option<SettingsDocument>,
    workspaces: Vec<WorkspaceRecord>,
}

impl Archive {
    fn empty() -> Self {
        Self {
            format: FORMAT.into(),
            version: VERSION,
            connections: Vec::new(),
            locale: None,
            settings: None,
            workspaces: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileRecord {
    id: String,
    metadata: ProfileMetadata,
}

/// A merge decision that kept local data because both sides changed the same value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigurationConflict {
    pub section: &'static str,
    pub key: String,
}

/// A merged configuration and the conflicts that the deterministic policy resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergedConfiguration {
    pub encoded: Vec<u8>,
    pub conflicts: Vec<ConfigurationConflict>,
}

impl SqliteStore {
    /// Export portable metadata within the current owner scope.
    pub async fn export_configuration(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<u8>, Error> {
        self.read(request, |db, owner| {
            let archive = Archive {
                format: FORMAT.into(),
                version: VERSION,
                connections: profiles::connections(db, owner)?
                    .iter()
                    .map(|profile| ProfileRecord {
                        id: profile.id().to_string(),
                        metadata: ProfileMetadata::from_profile(profile),
                    })
                    .collect(),
                locale: profiles::locale(db, owner)?.tag().map(str::to_owned),
                settings: settings::stored_settings(db, owner)?,
                workspaces: workspace::workspaces(db, owner)?
                    .into_iter()
                    .map(WorkspaceRecord::from)
                    .collect(),
            };
            let encoded = serde_json::to_vec(&archive).map_err(|_| Error::Internal)?;
            check_size(&encoded)?;
            Ok(encoded)
        })
        .await
    }

    /// Merge an archive atomically. A conflicting profile, workspace, locale,
    /// or settings value aborts the import.
    pub async fn import_configuration(
        &self,
        request: RequestContext<'_>,
        encoded: Vec<u8>,
    ) -> Result<(), Error> {
        check_size(&encoded)?;
        self.write(request, move |db, owner| {
            let archive = decode(&encoded)?;
            if let Some(imported) = archive.settings {
                match settings::stored_settings(db, owner)? {
                    Some(existing) if existing != imported => return Err(Error::Conflict),
                    Some(_) => {}
                    None => settings::write_settings(
                        db,
                        owner,
                        &String::from_utf8(imported.encode()?).map_err(|_| Error::Internal)?,
                    )?,
                }
            }

            for record in archive.connections {
                let id = record.id.parse()?;
                if profiles::connection_exists(db, owner, id)? {
                    return Err(Error::Conflict);
                }
                let profile = record.metadata.into_profile(id, None)?;
                profiles::save_connection(db, owner, &profile)?;
            }

            let mut existing = workspace::workspaces(db, owner)?
                .into_iter()
                .map(|workspace| workspace.name().to_owned())
                .collect::<BTreeSet<_>>();
            for record in archive.workspaces {
                let workspace = SavedWorkspace::try_from(record)?;
                if !existing.insert(workspace.name().to_owned()) {
                    return Err(Error::Conflict);
                }
                workspace::save_workspace(db, owner, workspace)?;
            }

            if let Some(tag) = archive.locale {
                let preference = LocalePreference::explicit(&tag)?;
                if profiles::locale(db, owner)?
                    .tag()
                    .is_some_and(|old| old != tag)
                {
                    return Err(Error::Conflict);
                }
                profiles::save_locale(db, owner, &preference)?;
            }
            Ok(())
        })
        .await
    }

    /// Replace the owner's configuration with an already merged archive.
    ///
    /// Credential references are preserved for connection ids that still
    /// exist. The archive never carries secret values or references.
    pub async fn replace_configuration(
        &self,
        request: RequestContext<'_>,
        encoded: Vec<u8>,
    ) -> Result<(), Error> {
        check_size(&encoded)?;
        self.write(request, move |db, owner| {
            let archive = decode(&encoded)?;
            replace(db, owner, archive)
        })
        .await
    }
}

/// Protect an exported metadata archive. Use an application-owned blocking worker.
pub fn encrypt_configuration(encoded: &[u8], passphrase: &Passphrase) -> Result<Vec<u8>, Error> {
    decode(encoded)?;
    passphrase.encrypt(encoded)
}

/// Authenticate and unwrap an archive before opening a database transaction.
pub fn decrypt_configuration(encrypted: &[u8], passphrase: &Passphrase) -> Result<Vec<u8>, Error> {
    let encoded = passphrase.decrypt(encrypted)?;
    decode(&encoded)?;
    Ok(encoded.to_vec())
}

/// Merge three versioned archives. The local value wins a same-value conflict
/// and the conflict is reported; the remote revision remains in transport
/// history so no data is silently discarded.
pub fn merge_configuration(
    base: Option<&[u8]>,
    local: &[u8],
    remote: &[u8],
) -> Result<MergedConfiguration, Error> {
    let base = match base {
        Some(encoded) => decode(encoded)?,
        None => Archive::empty(),
    };
    let local = decode(local)?;
    let remote = decode(remote)?;
    let mut conflicts = Vec::new();

    let base_connections = connection_map(&base.connections);
    let local_connections = connection_map(&local.connections);
    let remote_connections = connection_map(&remote.connections);
    let mut connections = Vec::new();
    for id in union_keys(&[&base_connections, &local_connections, &remote_connections]) {
        if let Some(record) = merge_entry(
            "connections",
            &id,
            base_connections.get(&id),
            local_connections.get(&id),
            remote_connections.get(&id),
            &mut conflicts,
        ) {
            connections.push(record);
        }
    }

    let base_workspaces = workspace_map(&base.workspaces);
    let local_workspaces = workspace_map(&local.workspaces);
    let remote_workspaces = workspace_map(&remote.workspaces);
    let mut workspaces = Vec::new();
    for name in union_keys(&[&base_workspaces, &local_workspaces, &remote_workspaces]) {
        if let Some(record) = merge_entry(
            "workspaces",
            &name,
            base_workspaces.get(&name),
            local_workspaces.get(&name),
            remote_workspaces.get(&name),
            &mut conflicts,
        ) {
            workspaces.push(record);
        }
    }

    let locale = merge_entry(
        "locale",
        "preference",
        base.locale.as_ref(),
        local.locale.as_ref(),
        remote.locale.as_ref(),
        &mut conflicts,
    );
    let settings = merge_settings(
        base.settings.as_ref(),
        local.settings.as_ref(),
        remote.settings.as_ref(),
        &mut conflicts,
    )?;

    let archive = Archive {
        format: FORMAT.into(),
        version: VERSION,
        connections,
        locale,
        settings,
        workspaces,
    };
    let encoded = serde_json::to_vec(&archive).map_err(|_| Error::Internal)?;
    check_size(&encoded)?;
    Ok(MergedConfiguration { encoded, conflicts })
}

fn connection_map(records: &[ProfileRecord]) -> BTreeMap<String, ProfileRecord> {
    records
        .iter()
        .map(|record| (record.id.clone(), record.clone()))
        .collect()
}

fn workspace_map(records: &[WorkspaceRecord]) -> BTreeMap<String, WorkspaceRecord> {
    records
        .iter()
        .map(|record| (record.name().to_owned(), record.clone()))
        .collect()
}

fn union_keys<V>(maps: &[&BTreeMap<String, V>]) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for map in maps {
        keys.extend(map.keys().cloned());
    }
    keys
}

fn merge_entry<T: Clone + Eq>(
    section: &'static str,
    key: &str,
    base: Option<&T>,
    local: Option<&T>,
    remote: Option<&T>,
    conflicts: &mut Vec<ConfigurationConflict>,
) -> Option<T> {
    if local == remote {
        return local.cloned();
    }
    if local == base {
        return remote.cloned();
    }
    if remote == base {
        return local.cloned();
    }
    conflicts.push(ConfigurationConflict {
        section,
        key: key.to_owned(),
    });
    local.cloned()
}

fn merge_settings(
    base: Option<&SettingsDocument>,
    local: Option<&SettingsDocument>,
    remote: Option<&SettingsDocument>,
    conflicts: &mut Vec<ConfigurationConflict>,
) -> Result<Option<SettingsDocument>, Error> {
    let base = base
        .map(|settings| serde_json::to_value(settings))
        .transpose()
        .map_err(|_| Error::Internal)?;
    let local = local
        .map(|settings| serde_json::to_value(settings))
        .transpose()
        .map_err(|_| Error::Internal)?;
    let remote = remote
        .map(|settings| serde_json::to_value(settings))
        .transpose()
        .map_err(|_| Error::Internal)?;
    let merged = merge_value(
        base.as_ref(),
        local.as_ref(),
        remote.as_ref(),
        "settings",
        conflicts,
    );
    merged
        .map(|value| serde_json::from_value(value).map_err(|_| Error::Internal))
        .transpose()
}

fn merge_value(
    base: Option<&Value>,
    local: Option<&Value>,
    remote: Option<&Value>,
    path: &str,
    conflicts: &mut Vec<ConfigurationConflict>,
) -> Option<Value> {
    if local == remote {
        return local.cloned();
    }
    if local == base {
        return remote.cloned();
    }
    if remote == base {
        return local.cloned();
    }
    if let (Some(Value::Object(local)), Some(Value::Object(remote))) = (local, remote) {
        let base = match base {
            Some(Value::Object(base)) => Some(base),
            _ => None,
        };
        let mut keys = BTreeSet::new();
        keys.extend(local.keys().cloned());
        keys.extend(remote.keys().cloned());
        if let Some(base) = base {
            keys.extend(base.keys().cloned());
        }
        let mut merged = Map::new();
        for key in keys {
            let child = format!("{path}.{key}");
            if let Some(value) = merge_value(
                base.and_then(|base| base.get(&key)),
                local.get(&key),
                remote.get(&key),
                &child,
                conflicts,
            ) {
                merged.insert(key, value);
            }
        }
        return Some(Value::Object(merged));
    }
    conflicts.push(ConfigurationConflict {
        section: "settings",
        key: path.to_owned(),
    });
    local.cloned()
}

fn replace(db: &Connection, owner: Owner, archive: Archive) -> Result<(), Error> {
    let existing = profiles::connections(db, owner)?
        .into_iter()
        .map(|profile| (profile.id(), profile.credential()))
        .collect::<BTreeMap<ConnectionId, Option<termera_domain::SecretRef>>>();
    let wanted = archive
        .connections
        .iter()
        .map(|record| record.id.clone())
        .collect::<BTreeSet<_>>();

    db.execute(
        "DELETE FROM workspaces WHERE tenant = ?1 AND user = ?2",
        params![owner.tenant_id.to_string(), owner.user_id.to_string()],
    )
    .map_err(crate::database::database_error)?;
    for id in existing.keys() {
        if !wanted.contains(&id.to_string()) {
            db.execute(
                "DELETE FROM connection_profiles WHERE tenant = ?1 AND user = ?2 AND id = ?3",
                params![
                    owner.tenant_id.to_string(),
                    owner.user_id.to_string(),
                    id.to_string()
                ],
            )
            .map_err(crate::database::database_error)?;
        }
    }

    for record in archive.connections {
        let id = record.id.parse()?;
        let credential = existing.get(&id).copied().flatten();
        let profile = record.metadata.into_profile(id, credential)?;
        profiles::save_connection(db, owner, &profile)?;
    }
    for record in archive.workspaces {
        let workspace = SavedWorkspace::try_from(record)?;
        workspace::save_workspace(db, owner, workspace)?;
    }

    let preference = match archive.locale {
        Some(tag) => LocalePreference::explicit(&tag)?,
        None => LocalePreference::default(),
    };
    profiles::save_locale(db, owner, &preference)?;
    match archive.settings {
        Some(document) => settings::write_settings(
            db,
            owner,
            &String::from_utf8(document.encode()?).map_err(|_| Error::Internal)?,
        ),
        None => settings::remove_settings(db, owner),
    }
}

fn decode(encoded: &[u8]) -> Result<Archive, Error> {
    check_size(encoded)?;
    let archive: Archive = serde_json::from_slice(encoded).map_err(|_| Error::InvalidInput)?;
    if archive.format != FORMAT {
        return Err(Error::InvalidInput);
    }
    if !matches!(archive.version, LEGACY_VERSION | VERSION) {
        return Err(Error::Unsupported);
    }
    if archive.connections.len() > MAX_PROFILES || archive.workspaces.len() > MAX_WORKSPACES {
        return Err(Error::ResourceExhausted);
    }
    Ok(archive)
}

fn check_size(encoded: &[u8]) -> Result<(), Error> {
    if encoded.len() > MAX_ARCHIVE_BYTES {
        return Err(Error::ResourceExhausted);
    }
    Ok(())
}
