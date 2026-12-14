// SPDX-License-Identifier: GPL-3.0-only

//! Operator-owned endpoints and credentials. Browsers can only bind profiles
//! to an existing approved account in the authenticated owner's catalog.
mod files;

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use termera_core::domain::{
    ConnectionId, ConnectionOrganization, ConnectionProfile, ConnectionTarget, Error, HostKeyStore,
    Owner, SshEndpoint, Store,
};
use termera_protocols::ssh::{SshProvider, format_fingerprint};
use termera_storage::SqliteStore;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{ApiError, HTTP_TIMEOUT, Web, json_content};

pub(crate) type Accounts = BTreeMap<Owner, (bool, Option<u64>)>;
const GROUP: &str = "Web profiles";

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Access {
    Disabled,
    Use,
    Manage,
}

pub(crate) struct Workstation {
    store: Arc<SqliteStore>,
    ssh: SshProvider,
    accounts: Accounts,
    directory: PathBuf,
    roles: Mutex<BTreeMap<Owner, Access>>,
    editing: tokio::sync::Mutex<()>,
    transfers: Mutex<BTreeMap<Owner, (String, CancellationToken)>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn filename(owner: Owner) -> String {
    format!("access-{}-{}.json", owner.tenant_id, owner.user_id)
}

impl Workstation {
    pub(crate) fn new(
        store: Arc<SqliteStore>,
        ssh: SshProvider,
        accounts: Accounts,
        directory: PathBuf,
    ) -> Result<Self, Error> {
        let mut roles = BTreeMap::new();
        for (&owner, &(admin, _)) in &accounts {
            let role = match fs::read(directory.join(filename(owner))) {
                Ok(bytes) if !admin => {
                    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?
                }
                Ok(_) => Access::Manage,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Access::Manage,
                Err(_) => return Err(Error::Unavailable),
            };
            roles.insert(owner, role);
        }
        Ok(Self {
            store,
            ssh,
            accounts,
            directory,
            roles: Mutex::new(roles),
            editing: tokio::sync::Mutex::new(()),
            transfers: Mutex::default(),
        })
    }

    pub(super) fn access(&self, owner: Owner) -> Result<Access, ApiError> {
        let (_, expiry) = self.accounts.get(&owner).ok_or(ApiError::UNAUTHORIZED)?;
        if expiry.is_some_and(|at| at <= now()) {
            return Err(ApiError::UNAUTHORIZED);
        }
        self.roles
            .lock()
            .map_err(|_| Error::Internal)?
            .get(&owner)
            .copied()
            .filter(|role| *role != Access::Disabled)
            .ok_or(ApiError::UNAUTHORIZED)
    }

    fn admin(&self, owner: Owner) -> bool {
        self.accounts.get(&owner).is_some_and(|rule| rule.0)
    }
}

impl Web {
    fn service(&self) -> Result<&Workstation, ApiError> {
        self.workstation
            .as_ref()
            .ok_or_else(|| Error::Unsupported.into())
    }

    fn revoke(&self, owner: Owner) {
        if let Ok(leases) = self.leases.lock() {
            for lease in leases.values().filter(|lease| lease.owner == owner) {
                lease.close();
            }
        }
        if let Ok(service) = self.service()
            && let Ok(transfers) = service.transfers.lock()
            && let Some((_, stop)) = transfers.get(&owner)
        {
            stop.cancel();
        }
    }
}

pub(crate) fn watch_expiry(web: &Arc<Web>) {
    let Some(service) = &web.workstation else {
        return;
    };
    for (&owner, &(_, expires)) in &service.accounts {
        if let Some(at) = expires {
            let state = web.clone();
            web.tasks.spawn(async move {
                while now() < at {
                    let remaining = at.saturating_sub(now()).min(3600);
                    tokio::select! {
                        _ = state.stop.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(remaining)) => {}
                    }
                }
                state.revoke(owner);
            });
        }
    }
}

pub(super) fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/workstation", get(catalog))
        .route("/profiles", post(profile))
        .route("/access", post(access))
        .layer(axum::extract::DefaultBodyLimit::max(4096))
        .layer(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                timeout(HTTP_TIMEOUT, next.run(req))
                    .await
                    .map_err(|_| ApiError::from(Error::DeadlineExceeded))
            },
        ))
        .merge(files::routes())
}

async fn catalog(State(web): State<Arc<Web>>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let owner = web.http_owner(&headers)?;
    let service = web.service()?;
    let request = web.request(owner, &|| false);
    let mut profiles = Vec::new();
    for profile in service.store.list_connections(request).await? {
        if let ConnectionTarget::Ssh {
            host,
            port,
            username,
        } = profile.target()
        {
            let endpoint = SshEndpoint::new(host, *port)?;
            let pin = service
                .store
                .trusted_host_key(request, &endpoint)
                .await?
                .map(format_fingerprint);
            profiles.push(json!({"id":profile.id().to_string(),"name":profile.name(),"host":host,"port":port,
                "username":username,"fingerprint":pin,"personal":profile.organization().group()==Some(GROUP)}));
        }
    }
    let mut users = Vec::new();
    if service.admin(owner) {
        let roles = service.roles.lock().map_err(|_| Error::Internal)?;
        for (&user, role) in roles.iter() {
            if user.tenant_id == owner.tenant_id && !service.admin(user) {
                users.push(json!({"user":user.user_id.to_string(),"role":role,"expires_at":service.accounts[&user].1}));
            }
        }
    }
    Ok(Json(
        json!({"profiles":profiles,"users":users,"role":service.access(owner)?,"instance":web.id_prefix,"account":format!("{}-{}",owner.tenant_id,owner.user_id)}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    user: String,
    role: Access,
}

async fn access(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<StatusCode, ApiError> {
    let owner = web.http_owner(&headers)?;
    json_content(&headers)?;
    let input: Grant = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let service = web.service()?;
    if !service.admin(owner) {
        return Err(Error::PermissionDenied.into());
    }
    let target = Owner {
        tenant_id: owner.tenant_id,
        user_id: input.user.parse()?,
    };
    if !service.accounts.contains_key(&target) || service.admin(target) {
        return Err(Error::NotFound.into());
    }
    // Serialize the short atomic replacement and in-memory change even if
    // the administrator disconnects before the blocking worker completes.
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let service = web.service()?;
        service.access(owner)?;
        let mut roles = service.roles.lock().map_err(|_| Error::Internal)?;
        let path = service.directory.join(filename(target));
        let tmp = path.with_extension("tmp");
        let data = serde_json::to_vec(&input.role).map_err(|_| Error::Internal)?;
        fs::write(&tmp, data)
            .and_then(|_| fs::rename(&tmp, path))
            .map_err(|_| Error::Unavailable)?;
        roles.insert(target, input.role);
        drop(roles);
        if input.role == Access::Disabled {
            web.revoke(target);
        }
        web.audit("access.change", Some(owner), None, "accepted");
        Ok(())
    })
    .await
    .map_err(|_| Error::Internal)??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Save {
        id: Option<String>,
        source: String,
        name: String,
    },
    Delete {
        id: String,
    },
}

async fn profile(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<StatusCode, ApiError> {
    let owner = web.http_owner(&headers)?;
    json_content(&headers)?;
    let input: Edit = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let service = web.service()?;
    let _guard = service.editing.try_lock().map_err(|_| Error::Conflict)?;
    if service.access(owner)? != Access::Manage {
        return Err(Error::PermissionDenied.into());
    }
    let request = web.request(owner, &|| false);
    let profiles = service.store.list_connections(request).await?;
    let find = |id: &str| {
        profiles
            .iter()
            .find(|p| p.id().to_string() == id)
            .ok_or(Error::NotFound)
    };
    let personal = |id: &str| {
        let p = find(id)?;
        if p.organization().group() != Some(GROUP) {
            return Err(Error::PermissionDenied);
        }
        Ok(p.id())
    };
    match input {
        Edit::Delete { id } => {
            service
                .store
                .delete_connection(request, personal(&id)?)
                .await?
        }
        Edit::Save { id, source, name } => {
            let approved = find(&source)?;
            if approved.organization().group() == Some(GROUP)
                || !matches!(approved.target(), ConnectionTarget::Ssh { .. })
            {
                return Err(Error::PermissionDenied.into());
            }
            let id = if let Some(id) = id {
                personal(&id)?
            } else {
                if profiles.len() >= 128 {
                    return Err(Error::ResourceExhausted.into());
                }
                let mut random = [0; 16];
                getrandom::fill(&mut random).map_err(|_| Error::Internal)?;
                let key = ConnectionId::new(u128::from_be_bytes(random))?;
                if profiles.iter().any(|p| p.id() == key) {
                    return Err(Error::Conflict.into());
                }
                key
            };
            let profile = ConnectionProfile::new_with_organization(
                id,
                name.trim().to_owned(),
                approved.target().clone(),
                approved.credential(),
                ConnectionOrganization::new(Some(GROUP.into()), vec![])?,
            )?;
            service.store.save_connection(request, profile).await?;
        }
    }
    web.audit("profile.change", Some(owner), None, "accepted");
    Ok(StatusCode::NO_CONTENT)
}
