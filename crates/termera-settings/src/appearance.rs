// SPDX-License-Identifier: GPL-3.0-only

//! Themes, terminal palettes, and background appearance.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use termera_domain::Error;

/// Minimum foreground-to-background contrast accepted for a custom terminal palette.
pub const MIN_TERMINAL_CONTRAST: f64 = 3.0;
const MAX_TERMINAL_THEME_NAME: usize = 64;
const MAX_BACKGROUND_ASSET: usize = 128;

/// A 24-bit sRGB colour rendered as `#RRGGBB`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Rgb {
    red: u8,
    green: u8,
    blue: u8,
}

impl Rgb {
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }

    pub const fn red(self) -> u8 {
        self.red
    }

    pub const fn green(self) -> u8 {
        self.green
    }

    pub const fn blue(self) -> u8 {
        self.blue
    }

    /// Parse a `#RRGGBB` value. The leading `#` is required.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let digits = text.strip_prefix('#').ok_or(Error::InvalidInput)?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::InvalidInput);
        }
        let channel = |start: usize| {
            u8::from_str_radix(&digits[start..start + 2], 16).map_err(|_| Error::InvalidInput)
        };
        Ok(Self {
            red: channel(0)?,
            green: channel(2)?,
            blue: channel(4)?,
        })
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.red, self.green, self.blue)
    }

    /// WCAG relative luminance for sRGB.
    pub fn relative_luminance(self) -> f64 {
        fn channel(value: u8) -> f64 {
            let value = f64::from(value) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.red) + 0.7152 * channel(self.green) + 0.0722 * channel(self.blue)
    }

    /// WCAG contrast ratio between two opaque colours, from 1.0 to 21.0.
    pub fn contrast_ratio(self, other: Self) -> f64 {
        let (first, second) = (self.relative_luminance(), other.relative_luminance());
        let (lighter, darker) = if first >= second {
            (first, second)
        } else {
            (second, first)
        };
        (lighter + 0.05) / (darker + 0.05)
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.to_hex())
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HexVisitor;

        impl<'de> de::Visitor<'de> for HexVisitor {
            type Value = Rgb;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a #RRGGBB colour")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Rgb::parse(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(HexVisitor)
    }
}

/// The user-interface theme. `System` follows the host or browser preference.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiTheme {
    #[default]
    System,
    Light,
    Dark,
    HighContrast,
}

impl UiTheme {
    pub const ALL: [Self; 4] = [Self::System, Self::Light, Self::Dark, Self::HighContrast];

    pub const fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::HighContrast => "high-contrast",
        }
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|theme| theme.id() == text)
            .ok_or(Error::InvalidInput)
    }
}

/// A built-in terminal palette.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuiltinTerminalTheme {
    TermeraDark,
    TermeraLight,
    TermeraHighContrast,
}

impl BuiltinTerminalTheme {
    pub const ALL: [Self; 3] = [
        Self::TermeraDark,
        Self::TermeraLight,
        Self::TermeraHighContrast,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::TermeraDark => "termera-dark",
            Self::TermeraLight => "termera-light",
            Self::TermeraHighContrast => "termera-high-contrast",
        }
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|theme| theme.id() == text)
            .ok_or(Error::InvalidInput)
    }

    pub fn palette(self) -> TerminalPalette {
        match self {
            Self::TermeraDark => TerminalPalette::dark(),
            Self::TermeraLight => TerminalPalette::light(),
            Self::TermeraHighContrast => TerminalPalette::high_contrast(),
        }
    }

    pub const fn default_for(theme: UiTheme) -> Self {
        match theme {
            UiTheme::Light => Self::TermeraLight,
            UiTheme::HighContrast => Self::TermeraHighContrast,
            UiTheme::System | UiTheme::Dark => Self::TermeraDark,
        }
    }
}

/// The sixteen ANSI colours plus the default foreground, background, and cursor.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalPalette {
    foreground: Rgb,
    background: Rgb,
    cursor: Rgb,
    ansi: [Rgb; 16],
}

impl TerminalPalette {
    pub fn new(
        foreground: Rgb,
        background: Rgb,
        cursor: Rgb,
        ansi: [Rgb; 16],
    ) -> Result<Self, Error> {
        let palette = Self {
            foreground,
            background,
            cursor,
            ansi,
        };
        palette.validate()?;
        Ok(palette)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.foreground.contrast_ratio(self.background) < MIN_TERMINAL_CONTRAST {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }

    pub const fn foreground(&self) -> Rgb {
        self.foreground
    }

    pub const fn background(&self) -> Rgb {
        self.background
    }

    pub const fn cursor(&self) -> Rgb {
        self.cursor
    }

    pub const fn ansi(&self) -> &[Rgb; 16] {
        &self.ansi
    }

    fn dark() -> Self {
        Self {
            foreground: Rgb::new(0xe6, 0xe9, 0xef),
            background: Rgb::new(0x10, 0x14, 0x1c),
            cursor: Rgb::new(0x6e, 0xe7, 0xb7),
            ansi: [
                Rgb::new(0x1b, 0x21, 0x30),
                Rgb::new(0xf8, 0x71, 0x71),
                Rgb::new(0x6e, 0xe7, 0xb7),
                Rgb::new(0xfb, 0xbf, 0x24),
                Rgb::new(0x60, 0xa5, 0xfa),
                Rgb::new(0xc0, 0x84, 0xfc),
                Rgb::new(0x22, 0xd3, 0xee),
                Rgb::new(0xd5, 0xdb, 0xe7),
                Rgb::new(0x4b, 0x55, 0x69),
                Rgb::new(0xfc, 0xa5, 0xa5),
                Rgb::new(0xa7, 0xf3, 0xd0),
                Rgb::new(0xfc, 0xd3, 0x4d),
                Rgb::new(0x93, 0xc5, 0xfd),
                Rgb::new(0xd8, 0xb4, 0xfe),
                Rgb::new(0x67, 0xe8, 0xf9),
                Rgb::new(0xf8, 0xfa, 0xfc),
            ],
        }
    }

    fn light() -> Self {
        Self {
            foreground: Rgb::new(0x1b, 0x21, 0x30),
            background: Rgb::new(0xf7, 0xf8, 0xfa),
            cursor: Rgb::new(0x0f, 0x76, 0x6e),
            ansi: [
                Rgb::new(0x1b, 0x21, 0x30),
                Rgb::new(0xb9, 0x1c, 0x1c),
                Rgb::new(0x12, 0x7a, 0x4e),
                Rgb::new(0x92, 0x5c, 0x00),
                Rgb::new(0x1d, 0x4e, 0xd8),
                Rgb::new(0x7e, 0x3a, 0xed),
                Rgb::new(0x0e, 0x74, 0x90),
                Rgb::new(0x47, 0x52, 0x63),
                Rgb::new(0x5b, 0x66, 0x78),
                Rgb::new(0xdc, 0x26, 0x26),
                Rgb::new(0x16, 0xa3, 0x4a),
                Rgb::new(0xb4, 0x53, 0x09),
                Rgb::new(0x25, 0x63, 0xeb),
                Rgb::new(0x93, 0x33, 0xea),
                Rgb::new(0x08, 0x91, 0xb2),
                Rgb::new(0x1b, 0x21, 0x30),
            ],
        }
    }

    fn high_contrast() -> Self {
        Self {
            foreground: Rgb::new(0xff, 0xff, 0xff),
            background: Rgb::new(0x00, 0x00, 0x00),
            cursor: Rgb::new(0x00, 0xff, 0x88),
            ansi: [
                Rgb::new(0x00, 0x00, 0x00),
                Rgb::new(0xff, 0x4d, 0x4d),
                Rgb::new(0x00, 0xff, 0x88),
                Rgb::new(0xff, 0xd7, 0x00),
                Rgb::new(0x4d, 0x9d, 0xff),
                Rgb::new(0xff, 0x6e, 0xf7),
                Rgb::new(0x00, 0xe5, 0xff),
                Rgb::new(0xff, 0xff, 0xff),
                Rgb::new(0x8a, 0x8a, 0x8a),
                Rgb::new(0xff, 0x9a, 0x9a),
                Rgb::new(0x8a, 0xff, 0xc1),
                Rgb::new(0xff, 0xf0, 0x8a),
                Rgb::new(0x9a, 0xc8, 0xff),
                Rgb::new(0xff, 0xb8, 0xfb),
                Rgb::new(0x8a, 0xf4, 0xff),
                Rgb::new(0xff, 0xff, 0xff),
            ],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CustomTerminalTheme {
    name: String,
    palette: TerminalPalette,
}

impl CustomTerminalTheme {
    pub fn new(name: String, palette: TerminalPalette) -> Result<Self, Error> {
        let theme = Self { name, palette };
        theme.validate()?;
        Ok(theme)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn palette(&self) -> &TerminalPalette {
        &self.palette
    }

    fn validate(&self) -> Result<(), Error> {
        if self.name.trim().is_empty()
            || self.name.len() > MAX_TERMINAL_THEME_NAME
            || self.name.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        self.palette.validate()
    }
}

/// A built-in or user-defined terminal palette.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalTheme {
    Builtin(BuiltinTerminalTheme),
    Custom(CustomTerminalTheme),
}

impl TerminalTheme {
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Builtin(_) => Ok(()),
            Self::Custom(theme) => theme.validate(),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Builtin(theme) => theme.id(),
            Self::Custom(theme) => theme.name(),
        }
    }

    pub fn palette(&self) -> TerminalPalette {
        match self {
            Self::Builtin(theme) => theme.palette(),
            Self::Custom(theme) => theme.palette().clone(),
        }
    }
}

impl Default for TerminalTheme {
    fn default() -> Self {
        Self::Builtin(BuiltinTerminalTheme::TermeraDark)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TerminalThemeWire {
    Builtin {
        id: BuiltinTerminalTheme,
    },
    Custom {
        name: String,
        palette: TerminalPalette,
    },
}

impl Serialize for TerminalTheme {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Builtin(id) => TerminalThemeWire::Builtin { id: *id },
            Self::Custom(theme) => TerminalThemeWire::Custom {
                name: theme.name.clone(),
                palette: theme.palette.clone(),
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TerminalTheme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = TerminalThemeWire::deserialize(deserializer)?;
        let theme = match wire {
            TerminalThemeWire::Builtin { id } => Self::Builtin(id),
            TerminalThemeWire::Custom { name, palette } => {
                Self::Custom(CustomTerminalTheme::new(name, palette).map_err(de::Error::custom)?)
            }
        };
        theme.validate().map_err(de::Error::custom)?;
        Ok(theme)
    }
}

/// A locally managed background image reference. The image bytes never enter settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackgroundAsset(String);

impl Serialize for BackgroundAsset {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BackgroundAsset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AssetVisitor;

        impl<'de> de::Visitor<'de> for AssetVisitor {
            type Value = BackgroundAsset;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a background asset identifier")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                BackgroundAsset::new(value.to_owned()).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(AssetVisitor)
    }
}

impl BackgroundAsset {
    pub fn new(asset: String) -> Result<Self, Error> {
        let valid = !asset.is_empty()
            && asset.len() <= MAX_BACKGROUND_ASSET
            && asset
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            && asset != "."
            && asset != "..";
        if !valid {
            return Err(Error::InvalidInput);
        }
        Ok(Self(asset))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Background treatment behind the workspace.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Background {
    #[default]
    Default,
    Color {
        value: Rgb,
    },
    Image {
        asset: BackgroundAsset,
        /// Dimming applied to the image, from 0 (none) to 100 (opaque overlay).
        dim: u8,
    },
}

impl Background {
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Default | Self::Color { .. } => Ok(()),
            Self::Image { dim, .. } if *dim <= 100 => Ok(()),
            Self::Image { .. } => Err(Error::InvalidInput),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppearanceSettings {
    theme: UiTheme,
    terminal_theme: TerminalTheme,
    background: Background,
}

impl AppearanceSettings {
    pub fn new(
        theme: UiTheme,
        terminal_theme: TerminalTheme,
        background: Background,
    ) -> Result<Self, Error> {
        let settings = Self {
            theme,
            terminal_theme,
            background,
        };
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.terminal_theme.validate()?;
        self.background.validate()
    }

    pub const fn theme(&self) -> UiTheme {
        self.theme
    }

    pub const fn terminal_theme(&self) -> &TerminalTheme {
        &self.terminal_theme
    }

    pub const fn background(&self) -> &Background {
        &self.background
    }
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: UiTheme::System,
            terminal_theme: TerminalTheme::default(),
            background: Background::Default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_round_trip_through_hex() {
        let colour = Rgb::parse("#1A2b3C").unwrap();
        assert_eq!(
            (colour.red(), colour.green(), colour.blue()),
            (0x1a, 0x2b, 0x3c)
        );
        assert_eq!(colour.to_hex(), "#1a2b3c");
        assert_eq!(Rgb::parse("1a2b3c"), Err(Error::InvalidInput));
        assert_eq!(Rgb::parse("#1a2b3"), Err(Error::InvalidInput));
        assert_eq!(Rgb::parse("#1a2b3g"), Err(Error::InvalidInput));
        assert!(Rgb::new(0, 0, 0).contrast_ratio(Rgb::new(255, 255, 255)) > 20.0);
        assert_eq!(
            Rgb::new(10, 10, 10).contrast_ratio(Rgb::new(10, 10, 10)),
            1.0
        );
    }

    #[test]
    fn built_in_palettes_remain_readable() {
        for theme in BuiltinTerminalTheme::ALL {
            let palette = theme.palette();
            assert!(palette.foreground.contrast_ratio(palette.background) >= 7.0);
            assert_eq!(palette.ansi.len(), 16);
        }
        let low_contrast = TerminalPalette::new(
            Rgb::new(0x80, 0x80, 0x80),
            Rgb::new(0x70, 0x70, 0x70),
            Rgb::new(0, 0, 0),
            [Rgb::new(0, 0, 0); 16],
        );
        assert_eq!(low_contrast, Err(Error::InvalidInput));
    }

    #[test]
    fn appearance_rejects_unknown_background_assets_and_wide_dimming() {
        assert!(BackgroundAsset::new("wallpaper-01.webp".to_owned()).is_ok());
        for invalid in ["", "../wallpaper", "a/b", "a\\b", "a b", "."] {
            assert_eq!(
                BackgroundAsset::new(invalid.to_owned()),
                Err(Error::InvalidInput)
            );
        }
        assert_eq!(
            Background::Image {
                asset: BackgroundAsset::new("wallpaper".to_owned()).unwrap(),
                dim: 101,
            }
            .validate(),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn themes_serialize_with_stable_names() {
        let appearance = AppearanceSettings::new(
            UiTheme::Dark,
            TerminalTheme::Builtin(BuiltinTerminalTheme::TermeraLight),
            Background::Color {
                value: Rgb::new(1, 2, 3),
            },
        )
        .unwrap();
        let json = serde_json::to_value(&appearance).unwrap();
        assert_eq!(json["theme"], "dark");
        assert_eq!(json["terminal_theme"]["kind"], "builtin");
        assert_eq!(json["terminal_theme"]["id"], "termera-light");
        assert_eq!(json["background"]["value"], "#010203");
        assert_eq!(
            serde_json::from_value::<AppearanceSettings>(json).unwrap(),
            appearance
        );
        assert_eq!(UiTheme::parse("high-contrast"), Ok(UiTheme::HighContrast));
        assert_eq!(UiTheme::parse("dim"), Err(Error::InvalidInput));
    }

    #[test]
    fn custom_terminal_theme_round_trips() {
        let palette = TerminalPalette::dark();
        let theme =
            TerminalTheme::Custom(CustomTerminalTheme::new("Ocean".to_owned(), palette).unwrap());
        let json = serde_json::to_string(&theme).unwrap();
        assert!(json.contains("\"name\":\"Ocean\""));
        assert_eq!(serde_json::from_str::<TerminalTheme>(&json).unwrap(), theme);
        assert!(CustomTerminalTheme::new(String::new(), TerminalPalette::dark()).is_err());
    }
}
