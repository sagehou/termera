// SPDX-License-Identifier: GPL-3.0-only

//! Bounded text helpers shared by the AI services.

use std::collections::VecDeque;

/// Longest detail string retained in an audit entry, a plan preview, or a
/// denial reason.
pub const MAX_DETAIL_CHARS: usize = 200;

/// Longest text retained in one bounded list entry.
pub const MAX_ENTRY_CHARS: usize = 4_096;

/// Copy `text` without control characters, stopping after `max` characters.
///
/// Newlines and tabs are data in prompts and audit details, so they are kept.
/// Every other control character is dropped instead of being rendered.
pub fn bounded_text(text: &str, max: usize) -> String {
    let mut output = String::new();
    let mut count = 0_usize;
    for character in text.chars() {
        if count >= max {
            break;
        }
        if character == '\n' || character == '\t' || !character.is_control() {
            output.push(character);
            count += 1;
        }
    }
    output
}

/// Copy `text` up to `max` bytes without splitting a UTF-8 character.
pub fn bounded_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Copy one line of `text`, replacing line breaks and bounds with spaces.
pub fn single_line(text: &str, max: usize) -> String {
    let mut output = String::new();
    let mut count = 0_usize;
    for character in text.chars() {
        if count >= max {
            break;
        }
        if character == '\n' || character == '\r' || character == '\t' {
            output.push(' ');
        } else if !character.is_control() {
            output.push(character);
        }
        count += 1;
    }
    output
}

/// A bounded set that keeps insertion order and rejects duplicates.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BoundedSet<T> {
    items: VecDeque<T>,
    capacity: usize,
}

impl<T: Eq> BoundedSet<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            items: VecDeque::new(),
            capacity,
        }
    }

    /// Insert `item`, returning `false` when the set is full.
    pub fn insert(&mut self, item: T) -> bool {
        if self.items.iter().any(|existing| existing == &item) {
            return true;
        }
        if self.items.len() >= self.capacity {
            return false;
        }
        self.items.push_back(item);
        true
    }

    pub fn contains(&self, item: &T) -> bool {
        self.items.iter().any(|existing| existing == item)
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub const fn capacity(&self) -> usize {
        self.capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_dropped_and_length_is_bounded() {
        let text = "a\u{0}b\u{7}c\nd\te";
        assert_eq!(bounded_text(text, 32), "abc\nd\te");
        assert_eq!(bounded_text(text, 3), "abc");
        assert_eq!(single_line("a\nb\tc", 32), "a b c");
    }

    #[test]
    fn byte_bounds_never_split_a_character() {
        assert_eq!(bounded_bytes("héllo", 2), "h");
        assert_eq!(bounded_bytes("héllo", 3), "hé");
        assert_eq!(bounded_bytes("hello", 32), "hello");
    }

    #[test]
    fn bounded_sets_keep_order_and_capacity() {
        let mut set = BoundedSet::new(2);
        assert!(set.insert("a"));
        assert!(set.insert("a"));
        assert!(set.insert("b"));
        assert!(!set.insert("c"));
        assert_eq!(set.iter().collect::<Vec<_>>(), vec![&"a", &"b"]);
        assert!(set.contains(&"b"));
        assert_eq!(set.len(), 2);
    }
}
