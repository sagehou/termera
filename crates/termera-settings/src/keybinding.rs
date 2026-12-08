// SPDX-License-Identifier: GPL-3.0-only

//! Stable command identifiers and validated keyboard chords.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use termera_domain::Error;

const MAX_BINDINGS: usize = 128;

/// Commands that a user may rebind. Ids are stable across releases.
pub const COMMANDS: &[&str] = &[
    "command.palette",
    "files.open",
    "files.preview",
    "files.new-folder",
    "files.rename",
    "files.delete",
    "files.refresh",
    "files.switch-pane",
    "terminal.capture",
    "terminal.release",
    "terminal.find",
    "terminal.select-all",
    "terminal.copy",
    "terminal.paste",
    "terminal.broadcast",
    "workspace.split-right",
    "workspace.split-below",
    "workspace.close-pane",
    "workspace.close-tab",
];

pub fn command_known(command: &str) -> bool {
    COMMANDS.contains(&command)
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Key {
    Character(char),
    Enter,
    Escape,
    Tab,
    Space,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Function(u8),
    Comma,
    Period,
    Slash,
    Semicolon,
    Quote,
    BracketLeft,
    BracketRight,
    Backslash,
    Minus,
    Equal,
    Backquote,
}

impl Key {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let mut characters = text.chars();
        let character = match (characters.next(), characters.next()) {
            (Some(character), None) => {
                (character.is_ascii_lowercase() || character.is_ascii_digit()).then_some(character)
            }
            _ => None,
        };
        if let Some(character) = character {
            return Ok(Self::Character(character));
        }
        let function = match text
            .strip_prefix('f')
            .and_then(|rest| rest.parse::<u8>().ok())
        {
            Some(number) if (1..=24).contains(&number) => Some(number),
            _ => None,
        };
        if let Some(number) = function {
            return Ok(Self::Function(number));
        }
        match text {
            "enter" => Ok(Self::Enter),
            "escape" => Ok(Self::Escape),
            "tab" => Ok(Self::Tab),
            "space" => Ok(Self::Space),
            "backspace" => Ok(Self::Backspace),
            "delete" => Ok(Self::Delete),
            "insert" => Ok(Self::Insert),
            "home" => Ok(Self::Home),
            "end" => Ok(Self::End),
            "pageup" => Ok(Self::PageUp),
            "pagedown" => Ok(Self::PageDown),
            "up" => Ok(Self::ArrowUp),
            "down" => Ok(Self::ArrowDown),
            "left" => Ok(Self::ArrowLeft),
            "right" => Ok(Self::ArrowRight),
            "comma" => Ok(Self::Comma),
            "period" => Ok(Self::Period),
            "slash" => Ok(Self::Slash),
            "semicolon" => Ok(Self::Semicolon),
            "quote" => Ok(Self::Quote),
            "bracketleft" => Ok(Self::BracketLeft),
            "bracketright" => Ok(Self::BracketRight),
            "backslash" => Ok(Self::Backslash),
            "minus" => Ok(Self::Minus),
            "equal" => Ok(Self::Equal),
            "backquote" => Ok(Self::Backquote),
            _ => Err(Error::InvalidInput),
        }
    }

    pub const fn is_character(self) -> bool {
        matches!(self, Self::Character(_))
    }

    pub const fn is_function(self) -> bool {
        matches!(self, Self::Function(_))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Character(character) => output.write_str(&character.to_string()),
            Self::Function(number) => write!(output, "f{number}"),
            Self::Enter => output.write_str("enter"),
            Self::Escape => output.write_str("escape"),
            Self::Tab => output.write_str("tab"),
            Self::Space => output.write_str("space"),
            Self::Backspace => output.write_str("backspace"),
            Self::Delete => output.write_str("delete"),
            Self::Insert => output.write_str("insert"),
            Self::Home => output.write_str("home"),
            Self::End => output.write_str("end"),
            Self::PageUp => output.write_str("pageup"),
            Self::PageDown => output.write_str("pagedown"),
            Self::ArrowUp => output.write_str("up"),
            Self::ArrowDown => output.write_str("down"),
            Self::ArrowLeft => output.write_str("left"),
            Self::ArrowRight => output.write_str("right"),
            Self::Comma => output.write_str("comma"),
            Self::Period => output.write_str("period"),
            Self::Slash => output.write_str("slash"),
            Self::Semicolon => output.write_str("semicolon"),
            Self::Quote => output.write_str("quote"),
            Self::BracketLeft => output.write_str("bracketleft"),
            Self::BracketRight => output.write_str("bracketright"),
            Self::Backslash => output.write_str("backslash"),
            Self::Minus => output.write_str("minus"),
            Self::Equal => output.write_str("equal"),
            Self::Backquote => output.write_str("backquote"),
        }
    }
}

/// A platform-independent keyboard chord. `meta` is Command on macOS and Super on Linux/Windows.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct KeyChord {
    control: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    key: Key,
}

impl KeyChord {
    pub fn new(control: bool, alt: bool, shift: bool, meta: bool, key: Key) -> Result<Self, Error> {
        let chord = Self {
            control,
            alt,
            shift,
            meta,
            key,
        };
        chord.validate()?;
        Ok(chord)
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.is_empty() || text.len() > 64 {
            return Err(Error::InvalidInput);
        }
        let mut control = false;
        let mut alt = false;
        let mut shift = false;
        let mut meta = false;
        let mut key = None;
        for part in text.split('+') {
            let part = part.to_ascii_lowercase();
            match part.as_str() {
                "" => return Err(Error::InvalidInput),
                "ctrl" | "control" if !control => control = true,
                "alt" | "option" if !alt => alt = true,
                "shift" if !shift => shift = true,
                "meta" | "cmd" | "command" | "super" | "win" if !meta => meta = true,
                _ if key.is_none() => key = Some(Key::parse(&part)?),
                _ => return Err(Error::InvalidInput),
            }
        }
        Self::new(control, alt, shift, meta, key.ok_or(Error::InvalidInput)?)
    }

    fn validate(self) -> Result<(), Error> {
        let modifier = self.control || self.alt || self.meta;
        let allowed = if self.key.is_character() {
            modifier
        } else {
            modifier || self.key.is_function()
        };
        allowed.then_some(()).ok_or(Error::InvalidInput)
    }

    pub const fn control(self) -> bool {
        self.control
    }

    pub const fn alt(self) -> bool {
        self.alt
    }

    pub const fn shift(self) -> bool {
        self.shift
    }

    pub const fn meta(self) -> bool {
        self.meta
    }

    pub const fn key(self) -> Key {
        self.key
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.control {
            parts.push("ctrl".to_owned());
        }
        if self.alt {
            parts.push("alt".to_owned());
        }
        if self.shift {
            parts.push("shift".to_owned());
        }
        if self.meta {
            parts.push("meta".to_owned());
        }
        parts.push(self.key.to_string());
        output.write_str(&parts.join("+"))
    }
}

impl Serialize for KeyChord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for KeyChord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ChordVisitor;

        impl<'de> de::Visitor<'de> for ChordVisitor {
            type Value = KeyChord;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a keyboard chord")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                KeyChord::parse(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(ChordVisitor)
    }
}

/// The default chord for a command on this platform.
pub fn default_binding(command: &str) -> Option<KeyChord> {
    let macos = cfg!(target_os = "macos");
    let primary = if macos { "meta" } else { "ctrl" };
    let chord = match command {
        "command.palette" => format!("{primary}+shift+p"),
        "files.open" => format!("{primary}+o"),
        "files.preview" => format!("{primary}+space"),
        "files.new-folder" => format!("{primary}+shift+n"),
        "files.rename" => "f2".to_owned(),
        "files.refresh" => format!("{primary}+r"),
        "files.switch-pane" => "f6".to_owned(),
        "terminal.capture" => "ctrl+alt+home".to_owned(),
        "terminal.release" => "ctrl+alt+escape".to_owned(),
        "terminal.find" => format!("{primary}+f"),
        "terminal.select-all" => format!("{primary}+shift+a"),
        "terminal.copy" => {
            if macos {
                "meta+c".to_owned()
            } else {
                "ctrl+shift+c".to_owned()
            }
        }
        "terminal.paste" => {
            if macos {
                "meta+v".to_owned()
            } else {
                "ctrl+shift+v".to_owned()
            }
        }
        "terminal.broadcast" => format!("{primary}+shift+b"),
        "workspace.split-right" => "ctrl+alt+right".to_owned(),
        "workspace.split-below" => "ctrl+alt+down".to_owned(),
        "workspace.close-pane" => format!("{primary}+shift+w"),
        "workspace.close-tab" => format!("{primary}+shift+q"),
        _ => return None,
    };
    KeyChord::parse(&chord).ok()
}

/// User overrides layered on the platform defaults.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Keybindings {
    overrides: BTreeMap<String, KeyChord>,
}

impl Keybindings {
    pub fn new(overrides: BTreeMap<String, KeyChord>) -> Result<Self, Error> {
        let bindings = Self { overrides };
        bindings.validate()?;
        Ok(bindings)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.overrides.len() > MAX_BINDINGS {
            return Err(Error::ResourceExhausted);
        }
        if !self.overrides.keys().all(|command| command_known(command)) {
            return Err(Error::InvalidInput);
        }
        let mut chords = BTreeMap::new();
        for command in COMMANDS {
            let duplicate = self
                .get(command)
                .is_some_and(|chord| chords.insert(chord, *command).is_some());
            if duplicate {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }

    pub fn get(&self, command: &str) -> Option<KeyChord> {
        if !command_known(command) {
            return None;
        }
        self.overrides
            .get(command)
            .copied()
            .or_else(|| default_binding(command))
    }

    pub fn overrides(&self) -> &BTreeMap<String, KeyChord> {
        &self.overrides
    }

    pub fn effective(&self) -> impl Iterator<Item = (&'static str, KeyChord)> + '_ {
        COMMANDS
            .iter()
            .filter_map(|command| self.get(command).map(|chord| (*command, chord)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> KeyChord {
        KeyChord::parse(text).unwrap()
    }

    #[test]
    fn chords_canonicalize_case_and_modifier_order() {
        assert_eq!(chord("Shift+Ctrl+P").to_string(), "ctrl+shift+p");
        assert_eq!(chord("cmd+alt+right").to_string(), "alt+meta+right");
        assert_eq!(chord("f6").to_string(), "f6");
        assert_eq!(chord("CTRL+SPACE").to_string(), "ctrl+space");
        assert_eq!(
            serde_json::from_str::<KeyChord>("\"ctrl+shift+p\"").unwrap(),
            chord("ctrl+shift+p")
        );
        assert_eq!(
            serde_json::to_string(&chord("meta+enter")).unwrap(),
            "\"meta+enter\""
        );
    }

    #[test]
    fn chords_reject_unsafe_or_ambiguous_forms() {
        for invalid in [
            "",
            "a",
            "shift+a",
            "ctrl+a+b",
            "ctrl+ctrl+a",
            "ctrl+",
            "enter",
            "ctrl+nonsense",
            "f25",
        ] {
            assert_eq!(
                KeyChord::parse(invalid),
                Err(Error::InvalidInput),
                "{invalid}"
            );
        }
    }

    #[test]
    fn defaults_are_unique_and_valid() {
        let bindings = Keybindings::default();
        let mut seen = BTreeMap::new();
        for (command, chord) in bindings.effective() {
            assert!(seen.insert(chord, command).is_none(), "duplicate {chord}");
        }
        assert!(bindings.get("command.palette").is_some());
        assert!(bindings.get("unknown.command").is_none());
        assert!(
            Keybindings::new(BTreeMap::from([(
                "unknown.command".to_owned(),
                chord("ctrl+alt+k"),
            )]))
            .is_err()
        );
    }

    #[test]
    fn overrides_cannot_duplicate_an_effective_chord() {
        let mut overrides = BTreeMap::new();
        overrides.insert("files.open".to_owned(), chord("ctrl+alt+u"));
        overrides.insert("files.refresh".to_owned(), chord("ctrl+alt+u"));
        assert_eq!(Keybindings::new(overrides.clone()), Err(Error::Conflict));

        overrides.remove("files.refresh");
        let bindings = Keybindings::new(overrides).unwrap();
        assert_eq!(bindings.get("files.open"), Some(chord("ctrl+alt+u")));
        assert_eq!(
            bindings.get("files.refresh"),
            default_binding("files.refresh")
        );
    }
}
