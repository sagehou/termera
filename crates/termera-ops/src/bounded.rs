// SPDX-License-Identifier: GPL-3.0-only

/// A capped collection that reports how many items were omitted.
///
/// Views must virtualize `items`; the cap keeps one sample or status response
/// from growing with the number of processes, sockets, or rules on the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedList<T> {
    items: Vec<T>,
    omitted: usize,
}

impl<T> BoundedList<T> {
    pub fn new(items: Vec<T>, omitted: usize) -> Self {
        Self { items, omitted }
    }

    pub fn empty() -> Self {
        Self {
            items: Vec::new(),
            omitted: 0,
        }
    }

    pub fn items(&self) -> &[T] {
        &self.items
    }

    pub fn omitted(&self) -> usize {
        self.omitted
    }

    pub fn is_truncated(&self) -> bool {
        self.omitted > 0
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl<T> Default for BoundedList<T> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<T> IntoIterator for BoundedList<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

/// Trims text to a bounded character count and removes terminal control bytes.
pub(crate) fn bounded_text(text: &str, max_chars: usize) -> String {
    let mut result = String::new();
    let mut count = 0;
    for character in text.trim().chars() {
        if count >= max_chars {
            break;
        }
        result.push(if character.is_control() {
            ' '
        } else {
            character
        });
        count += 1;
    }
    result.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_lists_report_omissions() {
        let list = BoundedList::new(vec![1, 2], 3);
        assert_eq!(list.items(), &[1, 2]);
        assert_eq!(list.omitted(), 3);
        assert_eq!(list.len(), 2);
        assert!(list.is_truncated());
        assert!(!BoundedList::<u8>::empty().is_truncated());
    }

    #[test]
    fn bounded_text_strips_controls_and_truncates() {
        assert_eq!(bounded_text("  hello\u{0}world  ", 64), "hello world");
        assert_eq!(bounded_text("abcdef", 3), "abc");
        assert_eq!(bounded_text("\u{1}\u{2}", 10), "");
    }
}
