// SPDX-License-Identifier: GPL-3.0-only

use crate::FixtureRow;
use slint::{Model, ModelNotify, ModelTracker};
use std::cell::{Cell, RefCell};

const GROUPS: usize = 100;
const GROUP_SIZE: usize = 1_000;
const TOTAL_ROWS: usize = GROUPS * GROUP_SIZE;

pub(super) struct FixtureRows {
    collapsed: Option<RefCell<[bool; GROUPS]>>,
    notify: ModelNotify,
    reads: Cell<u64>,
}

impl FixtureRows {
    pub(super) fn tree() -> Self {
        Self {
            collapsed: Some(RefCell::new([false; GROUPS])),
            notify: ModelNotify::default(),
            reads: Cell::new(0),
        }
    }

    pub(super) fn table() -> Self {
        Self {
            collapsed: None,
            notify: ModelNotify::default(),
            reads: Cell::new(0),
        }
    }

    pub(super) fn toggle_group(&self, id: i32) {
        let Ok(group) = usize::try_from(id) else {
            return;
        };
        if let Some(collapsed) = &self.collapsed {
            let mut groups = collapsed.borrow_mut();
            if let Some(entry) = groups.get_mut(group) {
                *entry = !*entry;
                drop(groups);
                self.notify.reset();
            }
        }
    }

    pub(super) fn reads(&self) -> u64 {
        self.reads.get()
    }
}

impl Model for FixtureRows {
    type Data = FixtureRow;

    fn row_count(&self) -> usize {
        match &self.collapsed {
            Some(groups) => {
                TOTAL_ROWS
                    - groups
                        .borrow()
                        .iter()
                        .filter(|&&collapsed| collapsed)
                        .count()
                        * (GROUP_SIZE - 1)
            }
            None => TOTAL_ROWS,
        }
    }

    fn row_data(&self, mut row: usize) -> Option<Self::Data> {
        self.reads.set(self.reads.get() + 1);
        let Some(groups) = &self.collapsed else {
            return (row < TOTAL_ROWS).then(|| FixtureRow {
                label: format!("Resource {row:05}").into(),
                detail: format!("{row:05}").into(),
                group: -1,
                expanded: false,
            });
        };

        for (group, &collapsed) in groups.borrow().iter().enumerate() {
            let size = if collapsed { 1 } else { GROUP_SIZE };
            if row < size {
                return Some(FixtureRow {
                    label: if row == 0 {
                        format!("Group {:03}", group + 1).into()
                    } else {
                        format!("Host {:03}/{row:03}", group + 1).into()
                    },
                    detail: "".into(),
                    group: if row == 0 { group as i32 } else { -1 },
                    expanded: row == 0 && !collapsed,
                });
            }
            row -= size;
        }
        None
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_indexes_the_full_fixture_without_allocating_rows_up_front() {
        let table = FixtureRows::table();
        assert_eq!(table.row_count(), TOTAL_ROWS);
        assert_eq!(table.reads(), 0);
        assert_eq!(table.row_data(TOTAL_ROWS - 1).unwrap().detail, "99999");
        assert!(table.row_data(TOTAL_ROWS).is_none());
    }

    #[test]
    fn collapsing_a_group_hides_only_its_children() {
        let tree = FixtureRows::tree();
        assert_eq!(tree.row_count(), TOTAL_ROWS);
        assert_eq!(tree.row_data(1).unwrap().label, "Host 001/001");
        tree.toggle_group(0);
        assert_eq!(tree.row_count(), TOTAL_ROWS - GROUP_SIZE + 1);
        assert!(!tree.row_data(0).unwrap().expanded);
        assert_eq!(tree.row_data(1).unwrap().group, 1);
        tree.toggle_group(0);
        assert_eq!(tree.row_count(), TOTAL_ROWS);
        assert_eq!(tree.row_data(TOTAL_ROWS - 1).unwrap().label, "Host 100/999");
    }
}
