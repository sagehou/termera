// SPDX-License-Identifier: GPL-3.0-only

//! Operator-provisioned Web service backed by the shared SQLite store and SSH provider.

use std::{
    collections::BTreeSet,
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    future::Future,
    io::{self, Read},
    net::IpAddr,
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use axum::http::{HeaderValue, Uri};
use serde::Deserialize;
use termera_ai::{
    SecretText,
    provider::{HttpTransport, ModelTransport, ProviderKind, ProviderProfile},
};
use termera_core::domain::{
    ConnectionId, ConnectionProfile, ConnectionTarget, Error, HostKeyStore, Owner, RequestContext,
    SecretRef, SshEndpoint, Store,
};
use termera_protocols::ssh::{SshOptions, SshProvider, parse_fingerprint};
use termera_security::{EncryptedVault, MAX_SECRET_BYTES, Passphrase, SecretBytes, SecretStore};
use termera_session::{SessionManager, SessionPolicy};
use termera_storage::SqliteStore;
use tokio::runtime::Handle;

use crate::web::{self, Credentials, HTTP_TIMEOUT, Listener, Web, decode_digest, invalid_config};

const MAX_PRINCIPALS: usize = 128;
const MAX_PRINCIPAL_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Principal {
    tenant_id: String,
    user_id: String,
    token_sha256: String,
    #[serde(default)]
    admin: bool,
    expires_at: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SshProfile {
    tenant_id: String,
    user_id: String,
    id: String,
    name: String,
    host: String,
    port: NonZeroU16,
    username: String,
    fingerprint: String,
}

struct State {
    store: Arc<SqliteStore>,
    vault: Arc<EncryptedVault>,
    _lock: File,
}

fn required_path(key: &'static str) -> io::Result<PathBuf> {
    env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("set {key}")))
}

fn required_env(key: &'static str) -> io::Result<String> {
    env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("set {key}")))
}

fn configured_models(
    kind: ProviderKind,
    endpoint: &str,
    names: &str,
    key: &SecretText,
) -> Result<Vec<ProviderProfile>, Error> {
    if names.len() > 4096
        || termera_ai::contains_secret(names)
        || termera_ai::contains_secret(endpoint)
        || names.contains(key.expose())
        || endpoint.contains(key.expose())
    {
        return Err(Error::InvalidInput);
    }
    let mut profiles = Vec::<ProviderProfile>::new();
    for name in names.split(',').map(str::trim) {
        if profiles.len() >= 16 || profiles.iter().any(|p| p.model() == name) {
            return Err(Error::InvalidInput);
        }
        profiles.push(ProviderProfile::new(kind, endpoint, name)?);
    }
    Ok(profiles)
}

/// Register one server-configured provider for every authenticated principal.
///
/// The credential is read from an operator-provided file, never from a browser
/// request. When `TERMERA_AI_PROVIDER` is absent the assistant stays text-only
/// until the embedding registers a provider itself.
fn configure_assistant(web: &Web) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(kind) = env::var("TERMERA_AI_PROVIDER") else {
        return Ok(());
    };
    let kind = match kind.as_str() {
        "openai" => ProviderKind::OpenAiCompatible,
        "anthropic" => ProviderKind::AnthropicCompatible,
        _ => {
            return Err(invalid_config("TERMERA_AI_PROVIDER must be openai or anthropic").into());
        }
    };
    let endpoint = required_env("TERMERA_AI_ENDPOINT")?;
    let models = match env::var_os("TERMERA_AI_MODELS") {
        Some(_) if env::var_os("TERMERA_AI_MODEL").is_some() => {
            return Err(
                invalid_config("set only one of TERMERA_AI_MODEL or TERMERA_AI_MODELS").into(),
            );
        }
        Some(_) => required_env("TERMERA_AI_MODELS")?,
        None => required_env("TERMERA_AI_MODEL")?,
    };
    let credential_path = required_path("TERMERA_AI_CREDENTIAL_FILE")?;
    let credential = SecretBytes::new(read_file(&credential_path, 8192)?)?;
    let credential = SecretText::new(
        std::str::from_utf8(credential.as_bytes())
            .map_err(|_| invalid_config("the AI credential file must be UTF-8"))?
            .trim_end_matches(['\r', '\n']),
    )?;
    let profiles = configured_models(kind, &endpoint, &models, &credential)?;
    let transport: Arc<dyn ModelTransport> = Arc::new(HttpTransport::new()?);
    for owner in web.owners() {
        web.assistant().register_models(
            owner,
            "default",
            profiles.clone(),
            SecretText::new(credential.expose())?,
            transport.clone(),
        )?;
    }
    Ok(())
}

fn read_bounded(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid_config("Web configuration exceeds its size limit"));
    }
    Ok(bytes)
}

fn read_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err(invalid_config("Web configuration must be a regular file"));
    }
    read_bounded(File::open(path)?, limit)
}

fn owner(tenant: &str, user: &str) -> Result<Owner, Error> {
    Ok(Owner {
        tenant_id: tenant.parse()?,
        user_id: user.parse()?,
    })
}

type Principals = (Credentials, web::workstation::Accounts);
fn parse_principals(contents: &[u8]) -> Result<Principals, Error> {
    let mut rules = web::workstation::Accounts::new();
    let accounts: Vec<Principal> =
        serde_json::from_slice(contents).map_err(|_| Error::InvalidInput)?;
    if accounts.is_empty() || accounts.len() > MAX_PRINCIPALS {
        return Err(Error::InvalidInput);
    }
    let mut credentials = Credentials::new();
    let mut digests = BTreeSet::new();
    for account in accounts {
        let owner = owner(&account.tenant_id, &account.user_id)?;
        rules.insert(owner, (account.admin, account.expires_at));
        let digest = decode_digest(&account.token_sha256).ok_or(Error::InvalidInput)?;
        if !digests.insert(digest) || credentials.insert(owner, digest).is_some() {
            return Err(Error::Conflict);
        }
    }
    Ok((credentials, rules))
}

fn principals() -> Result<Principals, Box<dyn std::error::Error>> {
    let path = required_path("TERMERA_WEB_PRINCIPALS_FILE")?;
    Ok(parse_principals(&read_file(&path, MAX_PRINCIPAL_BYTES)?)?)
}

impl State {
    async fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = required_path("TERMERA_WEB_DATA_DIR")?;
        let passphrase = required_path("TERMERA_WEB_VAULT_PASSPHRASE_FILE")?;
        let runtime = Handle::current();
        Ok(
            tokio::task::spawn_blocking(move || Self::open(&directory, &passphrase, runtime))
                .await??,
        )
    }

    fn open(directory: &Path, passphrase_file: &Path, runtime: Handle) -> Result<Self, Error> {
        let mut create = DirBuilder::new();
        create.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            create.mode(0o700);
        }
        create.create(directory).map_err(|_| Error::Unavailable)?;
        let metadata = fs::symlink_metadata(directory).map_err(|_| Error::Unavailable)?;
        if !metadata.is_dir() {
            return Err(Error::InvalidInput);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(Error::PermissionDenied);
            }
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(".lock"))
            .map_err(|_| Error::Unavailable)?;
        lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Error::Conflict,
            std::fs::TryLockError::Error(_) => Error::Unavailable,
        })?;
        let mut passphrase =
            String::from_utf8(read_file(passphrase_file, 1026).map_err(|_| Error::Unavailable)?)
                .map_err(|_| Error::InvalidInput)?;
        passphrase.truncate(passphrase.trim_end_matches(['\r', '\n']).len());
        let vault = EncryptedVault::open(directory.join("vault"), Passphrase::new(passphrase)?)?;
        let store = SqliteStore::open(directory.join("termera.sqlite3"), runtime)?;
        Ok(Self {
            store: Arc::new(store),
            vault: Arc::new(vault),
            _lock: lock,
        })
    }
}

fn validate_origin(bind: IpAddr, origin: &HeaderValue) -> io::Result<()> {
    let origin: Uri = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.parse().ok())
        .ok_or_else(|| invalid_config("invalid Web origin"))?;
    let origin_is_loopback = origin.host().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    if origin.scheme_str() == Some("https")
        || (origin.scheme_str() == Some("http") && bind.is_loopback() && origin_is_loopback)
    {
        Ok(())
    } else {
        Err(invalid_config(
            "set an HTTPS public origin for non-loopback Web service",
        ))
    }
}

pub async fn serve(
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = Listener::from_env()?;
    validate_origin(listener.bind.ip(), &listener.origin)?;
    let (credentials, rules) = principals()?;
    let state = State::from_env().await?;
    let ssh = SshProvider::new(state.store.clone(), state.vault.clone());
    let connector = ssh.connector(|_, _| Ok(SshOptions::default()));
    let sessions = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(connector),
        SessionPolicy::default(),
    ));
    let mut web = Web::new(
        listener.origin.clone(),
        credentials,
        state.store.clone(),
        sessions,
        true,
    )?;
    web.workstation = Some(web::workstation::Workstation::new(
        state.store.clone(),
        ssh,
        rules,
        required_path("TERMERA_WEB_DATA_DIR")?,
    )?);
    configure_assistant(&web)?;
    let web = Arc::new(web);
    web::workstation::watch_expiry(&web);
    web::run(listener, web, shutdown).await
}

/// Add one operator-approved password SSH profile while the service is stopped.
/// The password is read as bytes from stdin and encrypted before the profile is saved.
pub async fn provision_ssh(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let metadata: SshProfile = serde_json::from_slice(&read_file(path, 4096)?)
        .map_err(|_| invalid_config("invalid SSH profile manifest"))?;
    let owner = owner(&metadata.tenant_id, &metadata.user_id)?;
    if !principals()?.0.contains_key(&owner) {
        return Err(Error::PermissionDenied.into());
    }
    let id: ConnectionId = metadata.id.parse()?;
    let endpoint = SshEndpoint::new(&metadata.host, metadata.port)?;
    let fingerprint = parse_fingerprint(&metadata.fingerprint)?;
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let reference = SecretRef::new(u128::from_be_bytes(random))?;
    let profile = ConnectionProfile::new(
        id,
        metadata.name,
        ConnectionTarget::Ssh {
            host: endpoint.host().to_owned(),
            port: metadata.port,
            username: Some(metadata.username),
        },
        Some(reference),
    )?;
    let state = State::from_env().await?;
    let request = || RequestContext::new(owner, Instant::now() + HTTP_TIMEOUT, &|| false);
    match state.store.connection(request(), id).await {
        Ok(_) => return Err(Error::Conflict.into()),
        Err(Error::NotFound) => {}
        Err(error) => return Err(error.into()),
    }
    match state.store.trusted_host_key(request(), &endpoint).await? {
        Some(current) if current == fingerprint => {}
        Some(_) => return Err(Error::Conflict.into()),
        None => {
            state
                .store
                .set_trusted_host_key(request(), &endpoint, None, Some(fingerprint))
                .await?
        }
    }
    let vault = state.vault.clone();
    tokio::task::spawn_blocking(
        move || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let bytes = read_bounded(io::stdin().lock(), MAX_SECRET_BYTES)?;
            if bytes.is_empty() || std::str::from_utf8(&bytes).is_err() {
                return Err(Error::InvalidInput.into());
            }
            vault.write(owner, reference, &SecretBytes::new(bytes)?)?;
            Ok(())
        },
    )
    .await?
    .map_err(|error| -> Box<dyn std::error::Error> { error })?;
    if let Err(error) = state.store.save_connection(request(), profile).await {
        let vault = state.vault.clone();
        let _ = tokio::task::spawn_blocking(move || vault.delete(owner, reference)).await;
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_operator_model_list_as_one_unit() {
        let key = SecretText::new("disposable-test-value").unwrap();
        let configure = |names: &str| {
            configured_models(
                ProviderKind::AnthropicCompatible,
                "https://gateway.invalid/",
                names,
                &key,
            )
        };
        let profiles = configure("a, demo/b").unwrap();
        assert_eq!(profiles[0].model(), "a");
        assert_eq!(profiles[1].model(), "demo/b");
        assert_eq!(
            profiles[1].request_url(),
            "https://gateway.invalid/messages"
        );
        for invalid in ["", "a, ", "a,a", "bad id", "a,disposable-test-value"] {
            assert!(configure(invalid).is_err());
        }
        let too_many = (0..17).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        assert!(configure(&too_many).is_err());
    }

    fn principal(tenant: u128, user: u128, digest_byte: u8) -> serde_json::Value {
        json!({
            "tenant_id": format!("{tenant:032x}"),
            "user_id": format!("{user:032x}"),
            "token_sha256": format!("{digest_byte:02x}").repeat(32),
        })
    }

    #[test]
    fn provisioning_requires_unique_owners_and_digests() {
        let accounts = json!([
            principal(1, 1, 11),
            principal(1, 2, 22),
            principal(2, 1, 33)
        ]);
        let (credentials, _) = parse_principals(accounts.to_string().as_bytes()).unwrap();
        assert_eq!(credentials.len(), 3);
        assert_eq!(
            credentials[&owner(&format!("{:032x}", 1), &format!("{:032x}", 2)).unwrap()],
            [22; 32]
        );
        for invalid in [
            json!([]),
            json!([principal(0, 1, 11)]),
            json!([principal(1, 1, 11), principal(1, 1, 22)]),
            json!([principal(1, 1, 11), principal(2, 1, 11)]),
        ] {
            assert!(parse_principals(invalid.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn only_loopback_can_use_a_cleartext_browser_origin() {
        let local = "127.0.0.1".parse().unwrap();
        let any = "0.0.0.0".parse().unwrap();
        let check = |bind, origin| validate_origin(bind, &HeaderValue::from_static(origin));
        assert!(check(local, "http://127.0.0.1:8080").is_ok());
        assert!(check(local, "http://[::1]:8080").is_ok());
        assert!(check(any, "https://termera.invalid").is_ok());
        assert!(check(local, "http://termera.invalid").is_err());
        assert!(check(any, "http://127.0.0.1:8080").is_err());
    }

    #[tokio::test]
    async fn volume_lock_excludes_concurrent_provisioning_and_reopens() {
        let temp = tempfile::tempdir().unwrap();
        let passphrase = temp.path().join("fixture-passphrase");
        fs::write(&passphrase, "disposable volume lock fixture\n").unwrap();
        let path = temp.path().join("state");
        let runtime = Handle::current();
        let state = State::open(&path, &passphrase, runtime.clone()).unwrap();
        assert!(matches!(
            State::open(&path, &passphrase, runtime.clone()),
            Err(Error::Conflict)
        ));
        drop(state);
        assert!(State::open(&path, &passphrase, runtime).is_ok());
    }
}
