// SPDX-License-Identifier: GPL-3.0-only

//! Shared language resolution and localized messages for application controls.
#![forbid(unsafe_code)]

use std::{borrow::Cow, collections::BTreeMap, fmt};

use fluent_bundle::{FluentResource, concurrent::FluentBundle};
use icu_calendar::{Date, cal::Gregorian};
use icu_datetime::{FixedCalendarDateTimeFormatter, fieldsets::YMD};
use icu_decimal::{DecimalFormatter, input::Decimal};
use icu_locale_core::{
    Locale,
    subtags::{language, region, script},
};
use termera_domain::LocalePreference;

pub use fluent_bundle::FluentArgs;

include!(concat!(env!("OUT_DIR"), "/catalogs.rs"));

/// The product fallback used when a configured fallback is unavailable.
pub fn default_fallback() -> &'static str {
    DEFAULT_FALLBACK
}

pub fn complete_languages() -> impl Iterator<Item = &'static str> {
    COMPLETE.iter().copied()
}

/// The native language name supplied by `locales/catalog.json`.
pub fn language_label(tag: &str) -> Option<&'static str> {
    LABELS
        .iter()
        .find(|(candidate, _)| *candidate == tag)
        .map(|(_, label)| *label)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranslationError {
    InvalidCatalog,
    UnknownMessage,
    InvalidArguments,
    InvalidDate,
}

impl fmt::Display for TranslationError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::InvalidCatalog => "invalid translation catalog",
            Self::UnknownMessage => "unknown translation message",
            Self::InvalidArguments => "invalid translation arguments",
            Self::InvalidDate => "invalid calendar date",
        })
    }
}

impl std::error::Error for TranslationError {}

pub fn supported_languages() -> impl Iterator<Item = &'static str> {
    SOURCES.iter().map(|(tag, _)| *tag)
}

pub fn resolve_language<'a>(
    preference: &LocalePreference,
    environment: impl IntoIterator<Item = &'a str>,
) -> &'static str {
    match preference.tag() {
        Some(tag) => match_language(tag),
        None => environment.into_iter().find_map(match_language),
    }
    .unwrap_or(DEFAULT_FALLBACK)
}

fn match_language(tag: &str) -> Option<&'static str> {
    if tag.len() > 255 {
        return None;
    }
    let mut id = Locale::try_from_str(tag).ok()?.id;
    let available = |tag: &str| supported_languages().find(|candidate| *candidate == tag);
    if let Some(tag) = available(&id.to_string()) {
        return Some(tag);
    }

    id.variants = Default::default();
    let chinese = id.language == language!("zh");
    if chinese && id.script.is_none() {
        id.script = Some(match id.region {
            Some(r) if [region!("TW"), region!("HK"), region!("MO")].contains(&r) => {
                script!("Hant")
            }
            _ => script!("Hans"),
        });
    }
    if let Some(tag) = available(&id.to_string()) {
        return Some(tag);
    }
    id.region = None;
    available(&id.to_string()).or_else(|| {
        if chinese {
            None
        } else {
            available(id.language.as_str())
        }
    })
}

struct Catalog {
    messages: FluentBundle<FluentResource>,
    number: DecimalFormatter,
    date: FixedCalendarDateTimeFormatter<Gregorian, YMD>,
}

impl Catalog {
    fn new(tag: &str, source: &str) -> Result<Self, TranslationError> {
        let id = tag.parse().map_err(|_| TranslationError::InvalidCatalog)?;
        let locale = Locale::try_from_str(tag).map_err(|_| TranslationError::InvalidCatalog)?;
        let resource =
            FluentResource::try_new(source.into()).map_err(|_| TranslationError::InvalidCatalog)?;
        let mut messages = FluentBundle::new_concurrent(vec![id]);
        messages
            .add_resource(resource)
            .map_err(|_| TranslationError::InvalidCatalog)?;
        let number = DecimalFormatter::try_new(locale.clone().into(), Default::default())
            .map_err(|_| TranslationError::InvalidCatalog)?;
        let date = FixedCalendarDateTimeFormatter::try_new(locale.into(), YMD::medium())
            .map_err(|_| TranslationError::InvalidCatalog)?;
        Ok(Self {
            messages,
            number,
            date,
        })
    }
}

pub struct Translations {
    catalogs: BTreeMap<&'static str, Catalog>,
    selected: &'static str,
    fallback: &'static str,
    pseudo: bool,
}

impl Translations {
    pub fn new<'a>(
        preference: &LocalePreference,
        environment: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, TranslationError> {
        Self::new_with_fallback(preference, environment, None)
    }

    /// Build translations with a configured fallback for incomplete catalogs.
    /// An unsupported fallback uses the product default.
    pub fn new_with_fallback<'a>(
        preference: &LocalePreference,
        environment: impl IntoIterator<Item = &'a str>,
        fallback: Option<&str>,
    ) -> Result<Self, TranslationError> {
        let catalogs = SOURCES
            .iter()
            .map(|(tag, text)| Ok((*tag, Catalog::new(tag, text)?)))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            catalogs,
            selected: resolve_language(preference, environment),
            fallback: fallback
                .and_then(match_language)
                .unwrap_or(DEFAULT_FALLBACK),
            pseudo: false,
        })
    }

    pub fn set_preference<'a>(
        &mut self,
        preference: &LocalePreference,
        environment: impl IntoIterator<Item = &'a str>,
    ) {
        self.selected = resolve_language(preference, environment);
    }

    pub fn set_fallback(&mut self, fallback: Option<&str>) {
        self.fallback = fallback
            .and_then(match_language)
            .unwrap_or(DEFAULT_FALLBACK);
    }

    pub fn set_pseudo(&mut self, enabled: bool) {
        self.pseudo = enabled;
        self.catalogs
            .get_mut(DEFAULT_FALLBACK)
            .expect("English catalog")
            .messages
            .set_transform(enabled.then_some(pseudo_text));
    }

    pub fn language(&self) -> &'static str {
        if self.pseudo {
            DEFAULT_FALLBACK
        } else {
            self.selected
        }
    }

    pub const fn fallback_language(&self) -> &'static str {
        self.fallback
    }

    pub fn message(
        &self,
        id: &str,
        arguments: Option<&FluentArgs<'_>>,
    ) -> Result<String, TranslationError> {
        let selected_candidates = [self.selected, self.fallback, DEFAULT_FALLBACK];
        let pseudo_candidates = [DEFAULT_FALLBACK];
        let candidates: &[&'static str] = if self.pseudo {
            &pseudo_candidates
        } else {
            &selected_candidates
        };
        for &tag in candidates {
            let catalog = &self.catalogs[tag];
            if let Some(pattern) = catalog
                .messages
                .get_message(id)
                .and_then(|message| message.value())
            {
                let mut errors = Vec::new();
                let text = catalog
                    .messages
                    .format_pattern(pattern, arguments, &mut errors);
                if !errors.is_empty() {
                    return Err(TranslationError::InvalidArguments);
                }
                return Ok(if self.pseudo {
                    format!("［{text}］")
                } else {
                    text.into_owned()
                });
            }
        }
        Err(TranslationError::UnknownMessage)
    }

    pub fn number(&self, value: i64) -> String {
        self.active().number.format_to_string(&Decimal::from(value))
    }

    pub fn date(&self, year: i32, month: u8, day: u8) -> Result<String, TranslationError> {
        let date =
            Date::try_new_gregorian(year, month, day).map_err(|_| TranslationError::InvalidDate)?;
        Ok(self.active().date.format(&date).to_string())
    }

    pub fn connection_count(&self, count: u32) -> Result<String, TranslationError> {
        let mut args = FluentArgs::new();
        args.set("count", count);
        args.set("number", self.number(i64::from(count)));
        self.message("connection-count", Some(&args))
    }

    fn active(&self) -> &Catalog {
        &self.catalogs[self.language()]
    }
}

fn pseudo_text(text: &str) -> Cow<'_, str> {
    let mut expanded = String::with_capacity(text.len() * 2);
    for character in text.chars() {
        expanded.push_str(match character {
            'a' => "áá",
            'e' => "éé",
            'i' => "íí",
            'o' => "óó",
            'u' => "úú",
            'A' => "ÁÁ",
            'E' => "ÉÉ",
            'I' => "ÍÍ",
            'O' => "ÓÓ",
            'U' => "ÚÚ",
            other => {
                expanded.push(other);
                continue;
            }
        });
    }
    Cow::Owned(expanded)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use fluent_syntax::ast::Entry;
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct LocaleCase {
        #[serde(rename = "override")]
        override_tag: Option<String>,
        environment: Vec<String>,
        expected: String,
    }

    #[test]
    fn common_native_and_browser_language_cases() {
        let cases: Vec<LocaleCase> =
            serde_json::from_str(include_str!("../../../locales/matching-cases.json")).unwrap();
        for case in cases {
            let preference = case
                .override_tag
                .as_deref()
                .map(LocalePreference::explicit)
                .transpose()
                .unwrap()
                .unwrap_or_default();
            assert_eq!(
                resolve_language(&preference, case.environment.iter().map(String::as_str)),
                case.expected
            );
        }
    }

    fn catalog_keys(tag: &str, source: &str) -> BTreeSet<String> {
        let _ = Catalog::new(tag, source).unwrap();
        let resource = FluentResource::try_new(source.into()).unwrap();
        let mut found = BTreeSet::new();
        for entry in resource.entries() {
            if let Entry::Message(message) = entry {
                assert!(message.value.is_some());
                assert!(found.insert(message.id.name.to_owned()));
            }
        }
        assert!(!found.is_empty());
        found
    }

    #[test]
    fn catalogs_are_subsets_and_complete_ones_match_english() {
        let english = catalog_keys("en", SOURCES[0].1);
        let complete = complete_languages().collect::<BTreeSet<_>>();
        for &(tag, source) in SOURCES {
            let found = catalog_keys(tag, source);
            assert!(
                found.is_subset(&english),
                "catalog {tag} has keys missing from English"
            );
            if complete.contains(tag) {
                assert_eq!(found, english, "complete catalog {tag}");
            }
        }
        assert!(complete.contains("en"));
        assert!(complete.contains("zh-Hans"));
        assert!(complete.contains("zh-Hant"));
        assert!(complete.contains("ja"));
        assert!(complete.contains("de"));
        assert!(!complete.contains("fr"));
        assert_eq!(language_label("ja"), Some("日本語"));
        assert_eq!(language_label("unknown"), None);
    }

    fn plain(value: &str) -> String {
        value.replace(['\u{2068}', '\u{2069}'], "")
    }

    #[test]
    fn the_configured_fallback_fills_missing_messages() {
        let mut text =
            Translations::new_with_fallback(&LocalePreference::default(), ["fr-CA"], Some("de"))
                .unwrap();
        assert_eq!(text.language(), "fr");
        assert_eq!(text.fallback_language(), "de");
        text.catalogs.insert(
            "fr",
            Catalog::new("fr", "settings-title = Réglages").unwrap(),
        );
        text.catalogs.insert(
            "de",
            Catalog::new(
                "de",
                "settings-title = Einstellungen\nlanguage-label = Sprache",
            )
            .unwrap(),
        );
        assert_eq!(text.message("settings-title", None).unwrap(), "Réglages");
        assert_eq!(text.message("language-label", None).unwrap(), "Sprache");
        assert_eq!(text.message("language-english", None).unwrap(), "English");
        assert_eq!(
            text.message("unlisted-key", None),
            Err(TranslationError::UnknownMessage)
        );
        text.set_fallback(Some("unknown"));
        assert_eq!(text.fallback_language(), "en");
        assert_eq!(text.message("language-label", None).unwrap(), "Language");
    }

    #[test]
    fn script_and_language_fallbacks_use_the_new_catalogs() {
        let resolve = |tag: &str| {
            resolve_language(
                &LocalePreference::explicit(tag).unwrap(),
                std::iter::empty::<&str>(),
            )
        };
        assert_eq!(resolve("zh-TW"), "zh-Hant");
        assert_eq!(resolve("zh-HK"), "zh-Hant");
        assert_eq!(resolve("zh-Hant-CN"), "zh-Hant");
        assert_eq!(resolve("zh-CN"), "zh-Hans");
        assert_eq!(resolve("ja-JP"), "ja");
        assert_eq!(resolve("ko-KR"), "ko");
        assert_eq!(resolve("de-DE"), "de");
        assert_eq!(resolve("fr-CA"), "fr");
        assert_eq!(resolve("es-MX"), "es");
        assert_eq!(resolve("pt-BR"), "pt-BR");
        assert_eq!(resolve("pt-PT"), "en");
        assert_eq!(resolve("ru-RU"), "ru");
        assert_eq!(resolve("nl-NL"), "en");
    }

    #[test]
    fn a_missing_translation_uses_the_english_message() {
        let mut text = Translations::new(&LocalePreference::default(), ["zh-CN"]).unwrap();
        text.catalogs.insert(
            "zh-Hans",
            Catalog::new("zh-Hans", "settings-title = 设置").unwrap(),
        );
        assert_eq!(text.message("language-label", None).unwrap(), "Language");
        assert_eq!(
            text.message("unlisted-key", None),
            Err(TranslationError::UnknownMessage)
        );
    }

    #[test]
    fn switches_messages_plural_numbers_dates_and_pseudo_text() {
        let mut text = Translations::new(&LocalePreference::default(), ["en-US"]).unwrap();
        assert_eq!(plain(&text.connection_count(1).unwrap()), "1 connection");
        assert_eq!(
            plain(&text.connection_count(1234).unwrap()),
            "1,234 connections"
        );
        assert_eq!(text.date(2026, 12, 2).unwrap(), "Dec 2, 2026");
        assert_eq!(text.date(2026, 2, 30), Err(TranslationError::InvalidDate));
        let mut args = FluentArgs::new();
        args.set("profile", "production.example");
        assert_eq!(
            plain(&text.message("connection-open", Some(&args)).unwrap()),
            "Connect to production.example"
        );
        assert_eq!(
            text.message("connection-open", None),
            Err(TranslationError::InvalidArguments)
        );
        text.set_preference(&LocalePreference::explicit("zh-CN").unwrap(), ["en-GB"]);
        assert_eq!(text.language(), "zh-Hans");
        assert_eq!(plain(&text.connection_count(1234).unwrap()), "1,234 个连接");
        assert_eq!(text.date(2026, 12, 2).unwrap(), "2026年12月2日");
        text.set_pseudo(true);
        let pseudo = plain(&text.message("connection-open", Some(&args)).unwrap());
        assert!(pseudo.starts_with("［Cóónnééct"));
        assert!(pseudo.ends_with("production.example］"));
        text.set_pseudo(false);
        assert_eq!(text.language(), "zh-Hans");
    }
}
