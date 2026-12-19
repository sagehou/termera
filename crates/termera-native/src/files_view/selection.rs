// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;

use super::super::FileSelectionAction;

#[derive(Default)]
pub(super) struct Selection {
    rows: BTreeSet<usize>,
    pub(super) cursor: Option<usize>,
    anchor: Option<usize>,
}

impl Selection {
    pub(super) fn rows(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.rows.iter().copied()
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn single(&self) -> Option<usize> {
        if self.rows.len() == 1 {
            self.rows.first().copied()
        } else {
            None
        }
    }

    pub(super) fn mask(&self, count: usize) -> Vec<bool> {
        let mut mask = vec![false; count];
        for row in self.rows() {
            mask[row] = true;
        }
        mask
    }

    pub(super) fn select(&mut self, row: usize) {
        self.rows.clear();
        self.rows.insert(row);
        self.cursor = Some(row);
        self.anchor = Some(row);
    }

    pub(super) fn change(&mut self, action: FileSelectionAction, row: i32, count: usize) {
        let row = usize::try_from(row).ok().filter(|&row| row < count);
        match (action, row) {
            (FileSelectionAction::Toggle, Some(row)) => {
                if !self.rows.remove(&row) {
                    self.rows.insert(row);
                }
                self.cursor = Some(row);
                self.anchor = Some(row);
            }
            (FileSelectionAction::Range, Some(row)) => {
                let anchor = self.anchor.or(self.cursor).unwrap_or(row);
                self.rows = (anchor.min(row)..=anchor.max(row)).collect();
                self.cursor = Some(row);
                self.anchor = Some(anchor);
            }
            (FileSelectionAction::Focus, Some(row)) => self.cursor = Some(row),
            (FileSelectionAction::All, _) => {
                self.rows = (0..count).collect();
                self.cursor = self.cursor.or((count > 0).then_some(0));
                self.anchor = self.cursor;
            }
            (FileSelectionAction::Clear, _) => {
                self.rows.clear();
                self.anchor = self.cursor;
            }
            _ => {}
        }
    }

    pub(super) fn remap(&mut self, position: impl Fn(usize) -> Option<usize>) {
        self.rows = self.rows().filter_map(&position).collect();
        self.cursor = self.cursor.and_then(&position);
        self.anchor = self.anchor.and_then(position);
    }

    pub(super) fn discard_prefix(&mut self, count: usize) {
        if count > 0 {
            self.remap(|row| row.checked_sub(count));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_range_and_toggle_keep_a_stable_anchor() {
        let mut selection = Selection::default();
        selection.select(4);
        selection.change(FileSelectionAction::Focus, 2, 7);
        assert_eq!(selection.single(), Some(4));
        assert_eq!(selection.cursor, Some(2));

        selection.change(FileSelectionAction::Range, 2, 7);
        assert!(selection.rows().eq(2..=4));
        selection.change(FileSelectionAction::Range, 5, 7);
        assert!(selection.rows().eq(4..=5));

        selection.change(FileSelectionAction::Toggle, 4, 7);
        selection.change(FileSelectionAction::Toggle, 9, 7);
        assert_eq!(selection.single(), Some(5));
    }

    #[test]
    fn discarding_old_pages_never_retargets_selection() {
        let mut selection = Selection::default();
        selection.change(FileSelectionAction::All, -1, 5);
        selection.change(FileSelectionAction::Toggle, 3, 5);
        selection.discard_prefix(2);
        assert!(selection.rows().eq([0, 2]));
        assert_eq!(selection.cursor, Some(1));

        selection.change(FileSelectionAction::Clear, -1, 4);
        assert_eq!(selection.len(), 0);
        assert_eq!(selection.cursor, Some(1));
        selection.discard_prefix(2);
        assert_eq!(selection.cursor, None);
    }
}
