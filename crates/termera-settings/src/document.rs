// SPDX-License-Identifier: GPL-3.0-only

//! Versioned settings document, migration, and bounded JSON encoding.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use termera_domain::{Error, LocalePreference};

use crate::{
    appearance::{AppearanceSettings, BuiltinTerminalTheme, TerminalTheme, UiTheme},
    keybinding::{COMMANDS, KeyChord, Keybindings, command_known, default_binding},
};

/// The current settings schema version.
pub const SCHEMA_VERSION: u32 = 2;
/// Largest encoded settings document accepted by the service.
pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;

/// A value that migration replaced with a safe default or dropped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsWarning {
    UnknownTheme(String),
    UnknownTerminalTheme(String),
    UnknownCommand(String),
    InvalidBinding(String),
    InvalidFallbackLocale(String),
}

impl std::fmt::Display for SettingsWarning {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTheme(value) => write!(output, "unknown theme {value}"),
            Self::UnknownTerminalTheme(value) => write!(output, "unknown terminal theme {value}"),
            Self::UnknownCommand(value) => write!(output, "unknown command {value}"),
            Self::InvalidBinding(value) => write!(output, "invalid binding for {value}"),
            Self::InvalidFallbackLocale(value) => write!(output, "invalid fallback locale {value}"),
        }
    }
}

/// A decoded document and the migration decisions that were applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedSettings {
    pub document: SettingsDocument,
    pub warnings: Vec<SettingsWarning>,
}

/// Appearance, keybindings, and the locale used for missing translations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsDocument {
    appearance: AppearanceSettings,
    keybindings: Keybindings,
    locale_fallback: String,
}

impl SettingsDocument {
    pub fn new(
        appearance: AppearanceSettings,
        keybindings: Keybindings,
        locale_fallback: String,
    ) -> Result<Self, Error> {
        let document = Self {
            appearance,
            keybindings,
            locale_fallback,
        };
        document.validate()?;
        Ok(document)
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.appearance.validate()?;
        self.keybindings.validate()?;
        LocalePreference::explicit(&self.locale_fallback).map_err(|_| Error::InvalidInput)?;
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let encoded = serde_json::to_vec(&WireRef {
            version: SCHEMA_VERSION,
            appearance: &self.appearance,
            keybindings: &self.keybindings,
            locale_fallback: &self.locale_fallback,
        })
        .map_err(|_| Error::Internal)?;
        check_size(encoded.len())?;
        Ok(encoded)
    }

    pub fn decode(encoded: &[u8]) -> Result<DecodedSettings, Error> {
        check_size(encoded.len())?;
        #[derive(Deserialize)]
        struct VersionProbe {
            version: u32,
        }

        let probe: VersionProbe = serde_json::from_slice(encoded).map_err(|_| Error::InvalidInput)?;
        match probe.version {
            1 => migrate_v1(encoded),
            version if version == SCHEMA_VERSION => decode_v2(encoded),
            0 => Err(Error::InvalidInput),
            _ => Err(Error::Unsupported),
        }
    }

    pub const fn appearance(&self) -> &AppearanceSettings {
        &self.appearance
    }

    pub const fn keybindings(&self) -> &Keybindings {
        &self.keybindings
    }

    pub fn locale_fallback(&self) -> &str {
        &self.locale_fallback
    }
}

#[derive(Serialize)]
struct WireRef<'a> {
    version: u32,
    appearance: &'a AppearanceSettings,
    keybindings: &'a Keybindings,
    locale_fallback: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireOwned {
    version: u32,
    appearance: AppearanceSettings,
    keybindings: Keybindings,
    locale_fallback: String,
}

impl Serialize for SettingsDocument {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WireRef {
            version: SCHEMA_VERSION,
            appearance: &self.appearance,
            keybindings: &self.keybindings,
            locale_fallback: &self.locale_fallback,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SettingsDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireOwned::deserialize(deserializer)?;
        if wire.version != SCHEMA_VERSION {
            return Err(de::Error::custom("unsupported settings version"));
        }
        let document = Self {
            appearance: wire.appearance,
            keybindings: wire.keybindings,
            locale_fallback: wire.locale_fallback,
        };
        document.validate().map_err(de::Error::custom)?;
        Ok(document)
    }
}

impl Default for SettingsDocument {
    fn default() -> Self {
        Self {
            appearance: AppearanceSettings::default(),
            keybindings: Keybindings::default(),
            locale_fallback: "en".to_owned(),
        }
    }
}

fn decode_v2(encoded: &[u8]) -> Result<DecodedSettings, Error> {
    let wire: WireOwned = serde_json::from_slice(encoded).map_err(|_| Error::InvalidInput)?;
    if wire.version != SCHEMA_VERSION {
        return Err(Error::InvalidInput);
    }
    let document = SettingsDocument {
        appearance: wire.appearance,
        keybindings: wire.keybindings,
        locale_fallback: wire.locale_fallback,
    };
    document.validate()?;
    Ok(DecodedSettings {
        document,
        warnings: Vec::new(),
    })
}

fn migrate_v1(encoded: &[u8]) -> Result<DecodedSettings, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Wire {
        #[serde(rename = "version")]
        _version: u32,
        #[serde(default)]
        theme: Option<String>,
        #[serde(default)]
        terminal_theme: Option<serde_json::Value>,
        #[serde(default)]
        keybindings: BTreeMap<String, serde_json::Value>,
        #[serde(default)]
        locale_fallback: Option<String>,
    }

    let wire: Wire = serde_json::from_slice(encoded).map_err(|_| Error::InvalidInput)?;
    let mut warnings = Vec::new();

    let theme = match wire.theme.as_deref() {
        None => UiTheme::default(),
        Some(value) => match UiTheme::parse(value) {
            Ok(theme) => theme,
            Err(_) => {
                warnings.push(SettingsWarning::UnknownTheme(value.to_owned()));
                UiTheme::default()
            }
        },
    };
    let terminal_theme = match wire.terminal_theme {
        None => TerminalTheme::default(),
        Some(value) => match terminal_theme_from_value(value.clone()) {
            Some(theme) => theme,
            None => {
                let label = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "custom".to_owned());
                warnings.push(SettingsWarning::UnknownTerminalTheme(label));
                TerminalTheme::default()
            }
        },
    };
    let appearance = AppearanceSettings::new(
        theme,
        terminal_theme,
        crate::appearance::Background::default(),
    )?;

    let mut used = BTreeMap::new();
    for command in COMMANDS {
        if let Some(chord) = default_binding(command) {
            used.insert(chord, (*command).to_owned());
        }
    }
    let mut overrides = BTreeMap::new();
    for (command, value) in wire.keybindings {
        if !command_known(&command) {
            warnings.push(SettingsWarning::UnknownCommand(command));
            continue;
        }
        let Some(text) = value.as_str() else {
            warnings.push(SettingsWarning::InvalidBinding(command));
            continue;
        };
        let Ok(chord) = KeyChord::parse(text) else {
            warnings.push(SettingsWarning::InvalidBinding(command));
            continue;
        };
        if used.contains_key(&chord) {
            warnings.push(SettingsWarning::InvalidBinding(command));
            continue;
        }
        used.insert(chord, command.clone());
        overrides.insert(command, chord);
    }
    let keybindings = Keybindings::new(overrides)?;

    let locale_fallback = match wire.locale_fallback {
        None => "en".to_owned(),
        Some(tag) => match LocalePreference::explicit(&tag) {
            Ok(_) => tag,
            Err(_) => {
                warnings.push(SettingsWarning::InvalidFallbackLocale(tag));
                "en".to_owned()
            }
        },
    };

    let document = SettingsDocument::new(appearance, keybindings, locale_fallback)?;
    Ok(DecodedSettings {
        document,
        warnings,
    })
}

fn terminal_theme_from_value(value: serde_json::Value) -> Option<TerminalTheme> {
    if let Some(id) = value.as_str() {
        return BuiltinTerminalTheme::parse(id)
            .ok()
            .map(TerminalTheme::Builtin);
    }
    serde_json::from_value(value).ok()
}

fn check_size(bytes: usize) -> Result<(), Error> {
    if bytes > MAX_SETTINGS_BYTES {
        return Err(Error::ResourceExhausted);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_text(text: &str) -> Result<DecodedSettings, Error> {
        SettingsDocument::decode(text.as_bytes())
    }

    #[test]
    fn defaults_round_trip_at_the_current_version() {
        let document = SettingsDocument::default();
        let encoded = document.encode().unwrap();
        assert!(encoded.len() < MAX_SETTINGS_BYTES);
        let decoded = SettingsDocument::decode(&encoded).unwrap();
        assert_eq!(decoded.document, document);
        assert!(decoded.warnings.is_empty());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&encoded).unwrap()["version"],
            SCHEMA_VERSION
        );
    }

    #[test]
    fn version_one_migrates_valid_values_and_salvages_invalid_ones() {
        let decoded = decode_text(
            r#"{
                "version": 1,
                "theme": "dark",
                "terminal_theme": "termera-light",
                "keybindings": {
                    "files.open": "ctrl+alt+u",
                    "unknown.command": "ctrl+alt+k",
                    "files.rename": "a",
                    "files.refresh": "ctrl+alt+u"
                },
                "locale_fallback": "de"
            }"#,
        )
        .unwrap();
        assert_eq!(decoded.document.appearance().theme(), UiTheme::Dark);
        assert!(matches!(
            decoded.document.appearance().terminal_theme(),
            TerminalTheme::Builtin(BuiltinTerminalTheme::TermeraLight)
        ));
        assert_eq!(
            decoded
                .document
                .keybindings()
                .get("files.open")
                .unwrap()
                .to_string(),
            "ctrl+alt+u"
        );
        assert_eq!(decoded.document.locale_fallback(), "de");
        assert_eq!(
            decoded.warnings,
            vec![
                SettingsWarning::InvalidBinding("files.refresh".to_owned()),
                SettingsWarning::InvalidBinding("files.rename".to_owned()),
                SettingsWarning::UnknownCommand("unknown.command".to_owned()),
            ]
        );
    }

    #[test]
    fn version_one_defaults_missing_and_unknown_appearance() {
        let decoded = decode_text(
            r#"{"version": 1, "theme": "neon", "terminal_theme": "neon"}"#,
        )
        .unwrap();
        assert_eq!(
            decoded.document.appearance().theme(),
            UiTheme::System
        );
        assert_eq!(
            decoded.document.appearance().terminal_theme(),
            &TerminalTheme::default()
        );
        assert_eq!(
            decoded.warnings,
            vec![
                SettingsWarning::UnknownTheme("neon".to_owned()),
                SettingsWarning::UnknownTerminalTheme("neon".to_owned()),
            ]
        );
    }

    #[test]
    fn current_version_is_strict_about_unknown_values() {
        let current = String::from_utf8(SettingsDocument::default().encode().unwrap()).unwrap();
        let unknown_command = current.replace(
            r#""keybindings":{}"#,
            r#""keybindings":{"unknown.command":"ctrl+alt+k"}"#,
        );
        assert_eq!(
            decode_text(&unknown_command),
            Err(Error::InvalidInput)
        );
        let future = current.replace(r#""version":2"#, r#""version":3"#);
        assert_eq!(decode_text(&future), Err(Error::Unsupported));
        assert_eq!(decode_text("{}"), Err(Error::InvalidInput));
        assert_eq!(decode_text("not json"), Err(Error::InvalidInput));
    }

    #[test]
    fn duplicate_chords_and_oversized_documents_are_rejected() {
        let duplicate = decode_text(
            r#"{
                "version": 2,
                "appearance": {
                    "theme": "system",
                    "terminal_theme": {"kind": "builtin", "id": "termera-dark"},
                    "background": {"kind": "default"}
                },
                "keybindings": {
                    "files.open": "ctrl+alt+u",
                    "files.refresh": "ctrl+alt+u"
                },
                "locale_fallback": "en"
            }"#,
        );
        assert_eq!(duplicate, Err(Error::Conflict));
        let oversized = vec![b' '; MAX_SETTINGS_BYTES + 1];
        assert_eq!(
            SettingsDocument::decode(&oversized),
            Err(Error::ResourceExhausted)
        );
        assert_eq!(
            SettingsDocument::new(
                AppearanceSettings::default(),
                Keybindings::default(),
                String::new(),
            ),
            Err(Error::InvalidInput)
        );
    }
}
