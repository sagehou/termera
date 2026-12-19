// SPDX-License-Identifier: GPL-3.0-only

//! A saved gateway is a single OS credential. A load never combines a stored
//! secret with an address or model from an editable field.
use std::sync::Arc;

use slint::ComponentHandle;
use termera_ai::{
    SecretText,
    provider::{ProviderKind, ProviderProfile},
};
use termera_core::domain::{Error, Owner, SecretRef};
use termera_security::{OsVault, SecretBytes, SecretStore};

use super::{Gui, ShellWindow, model_profiles, render};

struct Gateway {
    profiles: Vec<ProviderProfile>,
    access: SecretText,
}

impl Gateway {
    fn new(mode: i32, endpoint: &str, models: &str, key: &str) -> Result<Self, Error> {
        let kind = match mode {
            1 => ProviderKind::OpenAiCompatible,
            2 => ProviderKind::AnthropicCompatible,
            _ => return Err(Error::InvalidInput),
        };
        if !endpoint.starts_with("https://")
            || !(8..=2048).contains(&key.len())
            || !key.bytes().all(|b| b.is_ascii_graphic())
            || endpoint.contains(key)
            || models.contains(key)
        {
            return Err(Error::InvalidInput);
        }
        let profiles = model_profiles(kind, endpoint, models);
        if profiles.is_empty() || profiles.iter().any(|p| p.request_url().contains(key)) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            profiles,
            access: SecretText::new(key)?,
        })
    }

    fn encode(&self) -> Result<SecretBytes, Error> {
        let first = &self.profiles[0];
        let names = self
            .profiles
            .iter()
            .map(ProviderProfile::model)
            .collect::<Vec<_>>()
            .join(",");
        let endpoint = base_url(first);
        let mut record = format!("v1\n{}\n{endpoint}\n{names}\n", first.kind().code()).into_bytes();
        record.extend_from_slice(self.access.expose().as_bytes());
        SecretBytes::new(record)
    }

    fn decode(bytes: &SecretBytes) -> Result<Self, Error> {
        let raw = std::str::from_utf8(bytes.as_bytes()).map_err(|_| Error::InvalidInput)?;
        let mut fields = raw.split('\n');
        let (Some("v1"), Some(kind), Some(endpoint), Some(names), Some(key), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(Error::InvalidInput);
        };
        let mode = match kind {
            "openai" => 1,
            "anthropic" => 2,
            _ => return Err(Error::InvalidInput),
        };
        Self::new(mode, endpoint, names, key)
    }
}

// An omitted path selects /v1, whereas a trailing slash selects the root.
pub(super) fn base_url(profile: &ProviderProfile) -> String {
    let mut base = profile.endpoint();
    if base
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.contains('/'))
    {
        base.push('/');
    }
    base
}

pub(super) fn credential(
    profile: &ProviderProfile,
    access: Option<&SecretText>,
) -> Result<SecretText, Error> {
    let endpoint = base_url(profile);
    match access {
        Some(key) if endpoint.starts_with("https://") => SecretText::new(key.expose()),
        None if !super::profiles(&endpoint, profile.model()).is_empty() => SecretText::new("local"),
        _ => Err(Error::AuthenticationFailed),
    }
}

enum Operation {
    Save(Gateway),
    Load,
    Forget,
}

impl Operation {
    fn run(self, store: &dyn SecretStore, owner: Owner) -> Result<Option<Gateway>, Error> {
        let slot = SecretRef::new(1)?;
        match self {
            Self::Save(gateway) => {
                store.write(owner, slot, &gateway.encode()?)?;
                Ok(Some(gateway))
            }
            Self::Load => Gateway::decode(&store.read(owner, slot)?).map(Some),
            Self::Forget => {
                store.delete(owner, slot)?;
                Ok(None)
            }
        }
    }
}

pub(super) fn bind(window: &ShellWindow, state: &Gui) {
    let weak = window.as_weak();
    let gui = state.clone();
    window.on_gateway_request(move |action, mode, endpoint, models, key| {
        let Some(window) = weak.upgrade() else { return };
        let mut shell = gui.borrow_mut();
        if !window.get_ai_supported()
            || !window.get_desktop_settings()
            || window.get_settings_section() != 4
            || shell.ai.locked()
        {
            return;
        }
        let op = match action {
            0 | 1 => {
                let Ok(gateway) =
                    Gateway::new(mode, endpoint.trim(), models.as_str(), key.as_str())
                else {
                    window.set_ai_config_status(-1);
                    return;
                };
                if action == 0 {
                    shell
                        .ai
                        .replace(gateway.profiles, Some(Arc::new(gateway.access)));
                    shell.ai.show_gateway(&window);
                    window.set_ai_config_status(1);
                    render(&window, &shell);
                    return;
                }
                Operation::Save(gateway)
            }
            2 => Operation::Load,
            3 => Operation::Forget,
            _ => return,
        };
        shell.ai.vault_busy = true;
        window.set_gateway_busy(true);
        window.set_ai_config_status(0);
        render(&window, &shell);
        let owner = shell.owner;
        let runtime = shell.ai.runtime.clone();
        let target = weak.clone();
        let state = std::rc::Rc::downgrade(&gui);
        if slint::spawn_local(async move {
            let result = runtime
                .spawn_blocking(move || op.run(&OsVault::model_gateway()?, owner))
                .await
                .unwrap_or(Err(Error::Unavailable));
            let (Some(gui), Some(window)) = (state.upgrade(), target.upgrade()) else {
                return;
            };
            let mut shell = gui.borrow_mut();
            shell.ai.vault_busy = false;
            window.set_gateway_busy(false);
            match result {
                Ok(Some(gateway)) => {
                    shell
                        .ai
                        .replace(gateway.profiles, Some(Arc::new(gateway.access)));
                    shell.ai.show_gateway(&window);
                    window.set_ai_config_status(2);
                }
                Ok(None) => {
                    if shell.ai.access.is_some() {
                        shell.ai.replace(Vec::new(), None);
                        shell.ai.show_gateway(&window);
                    }
                    window.set_ai_config_status(3);
                }
                Err(Error::NotFound) => window.set_ai_config_status(-3),
                Err(_) => window.set_ai_config_status(-2),
            }
            render(&window, &shell);
        })
        .is_err()
        {
            shell.ai.vault_busy = false;
            window.set_gateway_busy(false);
            window.set_ai_config_status(-2);
            render(&window, &shell);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_models_preserve_protocol_and_exact_request_target() {
        for (mode, path) in [(1, "chat/completions"), (2, "messages")] {
            for base in [
                "https://fixture.invalid/",
                "https://fixture.invalid:8443/api/v1",
            ] {
                let gateway = Gateway::new(mode, base, "a, b", "fixture-key").unwrap();
                let bytes = gateway.encode().unwrap();
                assert!(!format!("{bytes:?}").contains("fixture-key"));
                let decoded = Gateway::decode(&bytes).unwrap();
                assert_eq!(decoded.profiles, gateway.profiles);
                let profile = &decoded.profiles[1];
                assert!(profile.request_url().ends_with(path));
                assert_eq!(
                    credential(profile, None).err(),
                    Some(Error::AuthenticationFailed)
                );
                assert_eq!(
                    credential(profile, Some(&decoded.access)).unwrap().expose(),
                    "fixture-key"
                );
            }
        }
        let local = super::super::profiles("http://127.0.0.1/v1", "a");
        let access = SecretText::new("fixture-key").unwrap();
        assert!(credential(&local[0], Some(&access)).is_err());
        assert_eq!(credential(&local[0], None).unwrap().expose(), "local");
    }

    #[test]
    fn malformed_or_ambiguous_profiles_never_reach_the_store() {
        for (address, names, key) in [
            ("http://127.0.0.1/v1", "a", "fixture-key"),
            ("https://fixture.invalid/v1?token=x", "a", "fixture-key"),
            ("https://fixture.invalid/v1", "a,a", "fixture-key"),
            ("https://fixture.invalid/v1", "a", "invalid\nkey"),
            ("https://fixture.invalid/v1", "fixture-key", "fixture-key"),
        ] {
            assert!(Gateway::new(1, address, names, key).is_err());
        }
        let record = SecretBytes::new(
            b"v1\nopenai\nhttps://fixture.invalid/v1\na\nfixture-key\nextra".to_vec(),
        )
        .unwrap();
        assert!(Gateway::decode(&record).is_err());
    }

    #[cfg(feature = "shell-tests")]
    #[test]
    fn a_saved_gateway_is_bound_to_its_owner_and_can_be_forgotten() {
        use termera_core::domain::{TenantId, UserId};
        let dir = tempfile::tempdir().unwrap();
        let pass =
            termera_security::Passphrase::new("disposable fixture value".to_owned()).unwrap();
        let vault = termera_security::EncryptedVault::open(dir.path().join("vault"), pass).unwrap();
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let other = Owner {
            user_id: UserId::new(2).unwrap(),
            ..owner
        };
        let gateway = Gateway::new(2, "https://fixture.invalid/v1", "a", "fixture-key").unwrap();
        Operation::Save(gateway).run(&vault, owner).unwrap();
        assert_eq!(
            Operation::Load.run(&vault, other).err(),
            Some(Error::NotFound)
        );
        assert_eq!(
            Operation::Load
                .run(&vault, owner)
                .unwrap()
                .unwrap()
                .profiles[0]
                .kind(),
            ProviderKind::AnthropicCompatible
        );
        Operation::Forget.run(&vault, owner).unwrap();
        assert_eq!(
            Operation::Load.run(&vault, owner).err(),
            Some(Error::NotFound)
        );
    }
}
