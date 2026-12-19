// SPDX-License-Identifier: GPL-3.0-only

use super::{FileEntry, MAX_VISIBLE_ENTRIES, Selection, visible_label};

/// The provider owns the page order. Selection, keyboard and mutation callbacks
/// use the same visible indices, never a filename reconstructed from UI text.
#[derive(Default)]
pub(super) struct Listing {
    pub(super) loaded: Vec<FileEntry>,
    keys: Vec<String>,
    pub(super) visible: Vec<usize>,
    pub(super) query: String,
    pub(super) order: i32,
}

impl Listing {
    pub(super) fn len(&self) -> usize {
        self.visible.len()
    }

    pub(super) fn get(&self, row: usize) -> Option<&FileEntry> {
        self.loaded.get(*self.visible.get(row)?)
    }

    pub(super) fn filter(&mut self, query: &str, order: i32, selection: &mut Selection) {
        let query: String = query.chars().take(255).collect();
        if self.query == query && self.order == order {
            return;
        }
        self.query = query;
        self.order = order;
        *selection = Selection::default();
        self.rebuild();
    }

    pub(super) fn append(&mut self, entries: Vec<FileEntry>, selection: &mut Selection) {
        for entry in entries {
            self.keys
                .push(visible_label(&entry.name.as_os_str().to_string_lossy()).to_lowercase());
            self.loaded.push(entry);
        }
        let discard = self.loaded.len().saturating_sub(MAX_VISIBLE_ENTRIES);
        self.loaded.drain(..discard);
        self.keys.drain(..discard);
        if self.order == 0 {
            selection.discard_prefix(self.visible.partition_point(|&index| index < discard));
            self.rebuild();
        } else {
            // New pages can sort ahead of a selection. Remap the cursor,
            // anchor and selected rows by retained provider index.
            let previous = std::mem::take(&mut self.visible);
            self.rebuild();
            let mut positions = vec![None; self.loaded.len()];
            for (row, &index) in self.visible.iter().enumerate() {
                positions[index] = Some(row);
            }
            selection.remap(|row| positions[previous[row].checked_sub(discard)?]);
        }
    }

    fn rebuild(&mut self) {
        let query = self.query.to_lowercase();
        self.visible.clear();
        self.visible
            .extend((0..self.loaded.len()).filter(|&i| self.keys[i].contains(&query)));
        match self.order {
            1 => self
                .visible
                .sort_by(|&a, &b| self.keys[a].cmp(&self.keys[b])),
            2 => self
                .visible
                .sort_by(|&a, &b| self.keys[b].cmp(&self.keys[a])),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::files::{FileKind, FileName};

    fn file(name: &str) -> FileEntry {
        FileEntry {
            name: FileName::new(name).unwrap(),
            kind: FileKind::File,
            size: None,
        }
    }

    #[test]
    fn paging_discards_only_evicted_matches_and_never_retargets_sorted_selection() {
        let mut listing = Listing::default();
        let mut selection = Selection::default();
        let mut page = vec![file("hidden"), file("Ä-文"), file("ä-Z")];
        page.resize(MAX_VISIBLE_ENTRIES, file("other"));
        listing.append(page, &mut selection);
        listing.filter("ä-", 0, &mut selection);
        assert_eq!(listing.len(), 2);
        selection.select(1);
        listing.append(vec![file("x"), file("y")], &mut selection);
        assert_eq!(selection.single(), Some(0));
        assert_eq!(listing.get(0), Some(&file("ä-Z")));
        listing.filter("ä-", 1, &mut selection);
        assert_eq!(selection.single(), None);
        selection.select(0);
        listing.append(vec![file("ä-A"), file("ä-B")], &mut selection);
        assert_eq!(selection.single(), None);
        assert_eq!(listing.get(0), Some(&file("ä-A")));
        selection.select(1);
        listing.append(vec![file("ä-0")], &mut selection);
        assert_eq!(selection.single(), Some(2));
        assert_eq!(selection.cursor, Some(2));
        assert_eq!(listing.get(2), Some(&file("ä-B")));
        listing.filter("ä-", 2, &mut selection);
        assert_eq!(listing.get(0), Some(&file("ä-B")));
        assert!(listing.get(3).is_none());
        listing.filter(&"文".repeat(500), 0, &mut selection);
        assert_eq!(listing.query.chars().count(), 255);
        assert_eq!(listing.len(), 0);
    }
}
