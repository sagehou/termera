// SPDX-License-Identifier: GPL-3.0-only

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use russh::{
    client::{Handle, KeyboardInteractiveAuthResponse},
    keys::{Algorithm, PrivateKeyWithHashAlg, agent::client::AgentClient, decode_secret_key},
};
use termera_domain::{
    CapabilityFuture, ConnectionProfile, Error, Owner, SecretRef, SshFingerprint,
};
use termera_security::SecretBytes;

use super::{Client, SshProvider, fingerprint, protocol_error};

#[derive(Clone, Default)]
pub enum Authentication {
    #[default]
    Password,
    Key {
        passphrase: Option<SecretRef>,
    },
    Agent {
        fingerprint: SshFingerprint,
        socket: Option<PathBuf>,
    },
    KeyboardInteractive(Arc<dyn ChallengeResponder>),
}

pub struct Challenge {
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<Prompt>,
}

pub struct Prompt {
    pub label: String,
    pub echo: bool,
}

/// The application supplies credentials from the authenticated owner's prompt.
/// Prompt text is controlled by the remote host.
pub trait ChallengeResponder: Send + Sync {
    fn respond(&self, owner: Owner, challenge: Challenge)
    -> CapabilityFuture<'_, Vec<SecretBytes>>;
}

impl SshProvider {
    async fn use_credentials<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn termera_security::SecretStore) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let slot = self
            .credential_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let store = self.credentials.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work(store.as_ref())
        })
        .await
        .map_err(|_| Error::Internal)?
    }

    pub(super) async fn authenticate(
        &self,
        handle: &mut Handle<Client>,
        owner: Owner,
        profile: &ConnectionProfile,
        user: &str,
        choice: &Authentication,
    ) -> Result<(), Error> {
        let success = match choice {
            Authentication::Password => {
                let id = profile.credential().ok_or(Error::InvalidInput)?;
                let secret = self
                    .use_credentials(move |store| store.read(owner, id))
                    .await?;
                handle
                    .authenticate_password(user, secret_text(&secret)?)
                    .await
                    .map_err(protocol_error)?
                    .success()
            }
            Authentication::Key { passphrase } => {
                let id = profile.credential().ok_or(Error::InvalidInput)?;
                let passphrase = *passphrase;
                let key = self
                    .use_credentials(move |store| {
                        let secret = store.read(owner, id)?;
                        let passphrase = passphrase
                            .map(|reference| store.read(owner, reference))
                            .transpose()?;
                        let passphrase = passphrase.as_ref().map(secret_text).transpose()?;
                        decode_secret_key(secret_text(&secret)?, passphrase)
                            .map_err(|_| Error::AuthenticationFailed)
                    })
                    .await?;
                let hash = rsa_hash(handle, key.algorithm()).await?;
                handle
                    .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
                    .map_err(protocol_error)?
                    .success()
            }
            Authentication::Agent {
                fingerprint,
                socket,
            } => agent_auth(handle, user, *fingerprint, socket.as_deref()).await?,
            Authentication::KeyboardInteractive(responder) => {
                return interactive_auth(handle, owner, user, responder.as_ref()).await;
            }
        };
        if success {
            Ok(())
        } else {
            Err(Error::AuthenticationFailed)
        }
    }
}

fn secret_text(secret: &SecretBytes) -> Result<&str, Error> {
    std::str::from_utf8(secret.as_bytes()).map_err(|_| Error::AuthenticationFailed)
}

async fn rsa_hash(
    handle: &Handle<Client>,
    algorithm: Algorithm,
) -> Result<Option<russh::keys::HashAlg>, Error> {
    if !algorithm.is_rsa() {
        return Ok(None);
    }
    handle
        .best_supported_rsa_hash()
        .await
        .map_err(protocol_error)?
        .flatten()
        .map(Some)
        .ok_or(Error::Unsupported)
}

async fn agent_auth(
    handle: &mut Handle<Client>,
    user: &str,
    expected: SshFingerprint,
    socket: Option<&Path>,
) -> Result<bool, Error> {
    #[cfg(unix)]
    let agent = match socket {
        Some(path) => AgentClient::connect_uds(path).await,
        None => AgentClient::connect_env().await,
    };
    #[cfg(windows)]
    let agent = AgentClient::connect_named_pipe(
        socket.unwrap_or_else(|| Path::new(r"\\.\pipe\openssh-ssh-agent")),
    )
    .await;
    let mut agent = agent.map_err(|_| Error::Unavailable)?;
    let binding = handle.agent_session_binding().ok_or(Error::Unsupported)?;
    agent
        .bind_session(binding, false)
        .await
        .map_err(|_| Error::Unsupported)?;
    let key = agent
        .request_identities()
        .await
        .map_err(|_| Error::Unavailable)?
        .into_iter()
        .filter_map(|identity| match identity {
            russh::keys::agent::AgentIdentity::PublicKey { key, .. } => Some(key),
            _ => None,
        })
        .find(|key| fingerprint(key) == expected)
        .ok_or(Error::AuthenticationFailed)?;
    let hash = rsa_hash(handle, key.algorithm()).await?;
    Ok(handle
        .authenticate_publickey_with(user, key, hash, &mut agent)
        .await
        .map_err(|_| Error::AuthenticationFailed)?
        .success())
}

async fn interactive_auth(
    handle: &mut Handle<Client>,
    owner: Owner,
    user: &str,
    responder: &dyn ChallengeResponder,
) -> Result<(), Error> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(protocol_error)?;
    for round in 0..=8 {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Err(Error::AuthenticationFailed);
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                if round == 8
                    || prompts.len() > 8
                    || name.len() > 1024
                    || instructions.len() > 4096
                    || prompts.iter().any(|prompt| prompt.prompt.len() > 1024)
                {
                    return Err(Error::ResourceExhausted);
                }
                let count = prompts.len();
                let challenge = Challenge {
                    name,
                    instructions,
                    prompts: prompts
                        .into_iter()
                        .map(|p| Prompt {
                            label: p.prompt,
                            echo: p.echo,
                        })
                        .collect(),
                };
                let answers = if count == 0 {
                    Vec::new()
                } else {
                    responder.respond(owner, challenge).await?
                };
                if answers.len() != count
                    || answers.iter().any(|answer| answer.as_bytes().len() > 4096)
                {
                    return Err(Error::InvalidInput);
                }
                let responses = answers
                    .iter()
                    .map(|answer| secret_text(answer).map(str::to_owned))
                    .collect::<Result<Vec<_>, _>>()?;
                response = handle
                    .authenticate_keyboard_interactive_respond(responses)
                    .await
                    .map_err(protocol_error)?;
            }
        }
    }
    Err(Error::ResourceExhausted)
}
