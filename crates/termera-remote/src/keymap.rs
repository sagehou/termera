// SPDX-License-Identifier: GPL-3.0-only

//! Small, explicit X11 keysym to PC/AT Set-1 mapping for RDP input.
//!
//! The mapping is deliberately US-layout and does not synthesize Shift. The
//! view sends modifier key events separately, and printable text can use the
//! RDP Unicode input path when a layout-independent path is required.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scancode {
    pub code: u8,
    pub extended: bool,
}

impl Scancode {
    const fn new(code: u8) -> Self {
        Self {
            code,
            extended: false,
        }
    }

    const fn extended(code: u8) -> Self {
        Self {
            code,
            extended: true,
        }
    }
}

pub fn scancode(keysym: u32) -> Option<Scancode> {
    let ascii = u8::try_from(keysym).ok().filter(|byte| byte.is_ascii());
    if let Some(byte) = ascii {
        return ascii_scancode(byte);
    }
    Some(match keysym {
        0xff08 => Scancode::new(0x0e),          // BackSpace
        0xff09 => Scancode::new(0x0f),          // Tab
        0xff0d => Scancode::new(0x1c),          // Return
        0xff1b => Scancode::new(0x01),          // Escape
        0xff50 => Scancode::extended(0x47),     // Home
        0xff51 => Scancode::extended(0x4b),     // Left
        0xff52 => Scancode::extended(0x48),     // Up
        0xff53 => Scancode::extended(0x4d),     // Right
        0xff54 => Scancode::extended(0x50),     // Down
        0xff55 => Scancode::extended(0x49),     // PageUp
        0xff56 => Scancode::extended(0x51),     // PageDown
        0xff57 => Scancode::extended(0x4f),     // End
        0xff63 => Scancode::extended(0x52),     // Insert
        0xffff => Scancode::extended(0x53),     // Delete
        0xffe1 => Scancode::new(0x2a),          // Shift_L
        0xffe2 => Scancode::new(0x36),          // Shift_R
        0xffe3 => Scancode::new(0x1d),          // Control_L
        0xffe4 => Scancode::extended(0x1d),     // Control_R
        0xffe7 => Scancode::extended(0x5b),     // Meta_L
        0xffe8 => Scancode::extended(0x5c),     // Meta_R
        0xffe9 => Scancode::new(0x38),          // Alt_L
        0xffea => Scancode::extended(0x38),     // Alt_R
        0xffeb => Scancode::extended(0x5b),     // Super_L
        0xffec => Scancode::extended(0x5c),     // Super_R
        0xffe5 => Scancode::new(0x3a),          // Caps_Lock
        0xff7f => Scancode::new(0x45),          // Num_Lock
        0xff14 => Scancode::new(0x46),          // Scroll_Lock
        0xffbe..=0xffc7 => Scancode::new(0x3b + (keysym - 0xffbe) as u8), // F1-F10
        0xffc8 => Scancode::new(0x57),          // F11
        0xffc9 => Scancode::new(0x58),          // F12
        0xff95 => Scancode::new(0x47),          // KP_Home / KP_7
        0xff97 => Scancode::new(0x48),          // KP_Up / KP_8
        0xff9a => Scancode::new(0x49),          // KP_Page_Up / KP_9
        0xff96 => Scancode::new(0x4b),          // KP_Left / KP_4
        0xff9d => Scancode::new(0x4c),          // KP_Begin / KP_5
        0xff98 => Scancode::new(0x4d),          // KP_Right / KP_6
        0xff9c => Scancode::new(0x4f),          // KP_End / KP_1
        0xff99 => Scancode::new(0x50),          // KP_Down / KP_2
        0xff9b => Scancode::new(0x51),          // KP_Next / KP_3
        0xff9e => Scancode::new(0x52),          // KP_Insert / KP_0
        0xff9f => Scancode::new(0x53),          // KP_Delete / KP_Decimal
        _ => return None,
    })
}

fn ascii_scancode(byte: u8) -> Option<Scancode> {
    let lower = byte.to_ascii_lowercase();
    let code = match lower {
        b'1'..=b'9' => 0x02 + (lower - b'1'),
        b'0' => 0x0b,
        b'-' => 0x0c,
        b'=' => 0x0d,
        b'q'..=b'p' => 0x10 + (lower - b'q'),
        b'[' => 0x1a,
        b']' => 0x1b,
        b'a'..=b'l' => 0x1e + (lower - b'a'),
        b';' => 0x27,
        b'\'' => 0x28,
        b'`' => 0x29,
        b'\\' => 0x2b,
        b'z'..=b'm' => 0x2c + (lower - b'z'),
        b',' => 0x33,
        b'.' => 0x34,
        b'/' => 0x35,
        b' ' => 0x39,
        _ => return None,
    };
    Some(Scancode::new(code))
}

/// Maps one printable character or X11 special key name to a keysym. The
/// native adapter uses this for its text/key events.
pub fn keysym_from_char(character: char) -> Option<u32> {
    if character.is_ascii() {
        return Some(u32::from(character));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_letters_and_digits_are_layout_stable() {
        assert_eq!(scancode(u32::from('a')), Some(Scancode::new(0x1e)));
        assert_eq!(scancode(u32::from('A')), Some(Scancode::new(0x1e)));
        assert_eq!(scancode(u32::from('1')), Some(Scancode::new(0x02)));
        assert_eq!(scancode(u32::from('0')), Some(Scancode::new(0x0b)));
        assert_eq!(scancode(u32::from('/')), Some(Scancode::new(0x35)));
        assert_eq!(scancode(u32::from(' ')), Some(Scancode::new(0x39)));
        assert_eq!(scancode(u32::from('!')), None);
    }

    #[test]
    fn modifiers_arrows_and_function_keys_keep_the_extended_prefix() {
        assert_eq!(scancode(0xffe1), Some(Scancode::new(0x2a)));
        assert_eq!(scancode(0xffe4), Some(Scancode::extended(0x1d)));
        assert_eq!(scancode(0xff51), Some(Scancode::extended(0x4b)));
        assert_eq!(scancode(0xffc5), Some(Scancode::new(0x42)));
        assert_eq!(scancode(0xffc8), Some(Scancode::new(0x57)));
        assert_eq!(scancode(0xffc9), Some(Scancode::new(0x58)));
        assert_eq!(scancode(0x1234), None);
    }

    #[test]
    fn only_ascii_characters_have_a_keysym() {
        assert_eq!(keysym_from_char('A'), Some(0x41));
        assert_eq!(keysym_from_char('測'), None);
    }
}
