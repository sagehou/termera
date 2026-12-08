// SPDX-License-Identifier: GPL-3.0-only

//! Versioned application settings for appearance, terminal palettes, and keybindings.
//!
//! The crate is UI-independent. It validates values, migrates older documents,
//! and bounds encoded size so settings can be stored, exported, and synchronized
//! through the shared configuration archive.
#![forbid(unsafe_code)]

mod appearance;
mod document;
mod keybinding;

pub use appearance::{
    AppearanceSettings, Background, BackgroundAsset, BuiltinTerminalTheme, CustomTerminalTheme,
    MIN_TERMINAL_CONTRAST, Rgb, TerminalPalette, TerminalTheme, UiTheme,
};
pub use document::{
    DecodedSettings, MAX_SETTINGS_BYTES, SCHEMA_VERSION, SettingsDocument, SettingsWarning,
};
pub use keybinding::{
    COMMANDS, Key, KeyChord, Keybindings, command_known, default_binding,
};
