// SPDX-License-Identifier: GPL-3.0-only

use std::fs;

use slint::{Model, SharedString};

use super::super::FileSelectionAction;
use super::{Gui, Notice, ShellWindow, WINDOW_FILES, applied};

/// Exercise multi-selection, batch copy limits and grouped deletion through
/// the generated Slint callbacks. The fixture stays disposable and no task is
/// left running when this returns.
pub(super) async fn run(window: &ShellWindow, gui: &Gui) -> Result<(), Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    let destination = fixture.path().join("destination");
    fs::create_dir(&source)?;
    fs::create_dir(&destination)?;

    let source_payload = b"source copy";
    let existing_payload = b"existing destination";
    fs::write(source.join("copy-a.txt"), source_payload)?;
    fs::write(source.join("copy-b.txt"), b"second copy")?;
    for index in 1..=18 {
        fs::write(source.join(format!("bulk-{index:02}.txt")), [])?;
    }
    fs::write(source.join("delete-a.txt"), b"delete a")?;
    fs::write(source.join("delete-b.txt"), b"delete b")?;
    fs::create_dir(source.join("empty-dir"))?;
    fs::create_dir(source.join("nonempty-dir"))?;
    fs::write(source.join("nonempty-dir/keep.txt"), b"keep")?;
    fs::write(destination.join("copy-a.txt"), existing_payload)?;

    let mut finished = gui.borrow().files.finished.subscribe();
    window.set_page(WINDOW_FILES);
    window.invoke_files_mount(fixture.path().to_string_lossy().as_ref().into());
    applied(&mut finished).await?;
    assert!(window.get_files_mounted());

    let row_of = |side: usize, name: &str| -> i32 {
        let rows = if side == 0 {
            window.get_files_left_rows()
        } else {
            window.get_files_right_rows()
        };
        rows.iter()
            .position(|row| row.name == name)
            .unwrap_or_else(|| panic!("fixture entry {name}")) as i32
    };
    let directory_row = |side: usize, name: &str| -> i32 {
        let rows = if side == 0 {
            window.get_files_left_rows()
        } else {
            window.get_files_right_rows()
        };
        rows.iter()
            .position(|row| row.directory && row.name == name)
            .unwrap_or_else(|| panic!("fixture directory {name}")) as i32
    };
    let count = |side: usize| {
        if side == 0 {
            window.get_files_left_selection_count()
        } else {
            window.get_files_right_selection_count()
        }
    };
    let cursor = |side: usize| {
        if side == 0 {
            window.get_files_left_selected()
        } else {
            window.get_files_right_selected()
        }
    };
    let selection = |side: usize| {
        if side == 0 {
            window.get_files_left_selection()
        } else {
            window.get_files_right_selection()
        }
    };
    let selected =
        |side: usize, row: i32| -> bool { selection(side).row_data(row as usize).unwrap_or(false) };

    window.invoke_files_navigate(0, directory_row(0, "source"));
    applied(&mut finished).await?;
    window.invoke_files_navigate(1, directory_row(1, "destination"));
    applied(&mut finished).await?;
    assert!(!window.get_files_busy());

    // Ordinary selection and the focus cursor stay scoped to their pane.
    let copy_a = row_of(0, "copy-a.txt");
    let copy_b = row_of(0, "copy-b.txt");
    window.invoke_files_select(0, copy_a);
    assert_eq!(count(0), 1);
    assert_eq!(cursor(0), copy_a);
    assert!(selected(0, copy_a));
    assert_eq!(
        selection(0).row_count(),
        window.get_files_left_rows().row_count()
    );
    let right_copy_a = row_of(1, "copy-a.txt");
    window.invoke_files_select(1, right_copy_a);
    assert_eq!(count(0), 1);
    assert_eq!(count(1), 1);
    assert_eq!(cursor(1), right_copy_a);

    // Toggle adds a row, focus only moves the cursor, and range extends from
    // the anchor left by the last toggle.
    window.invoke_files_change_selection(0, copy_b, FileSelectionAction::Toggle);
    assert_eq!(count(0), 2);
    assert!(selected(0, copy_a) && selected(0, copy_b));
    assert_eq!(cursor(0), copy_b);
    let bulk_one = row_of(0, "bulk-01.txt");
    window.invoke_files_change_selection(0, bulk_one, FileSelectionAction::Focus);
    assert_eq!(count(0), 2);
    assert_eq!(cursor(0), bulk_one);
    assert!(selected(0, copy_a) && selected(0, copy_b));
    let bulk_two = row_of(0, "bulk-02.txt");
    window.invoke_files_change_selection(0, bulk_two, FileSelectionAction::Range);
    let (range_start, range_end) = (copy_b.min(bulk_two), copy_b.max(bulk_two));
    assert_eq!(count(0), range_end - range_start + 1);
    assert!(selected(0, range_start) && selected(0, range_end));

    // Select-all and clear operate on the loaded page, and an out-of-range
    // row cannot extend the model.
    window.invoke_files_change_selection(0, -1, FileSelectionAction::All);
    assert_eq!(count(0), window.get_files_left_rows().row_count() as i32);
    assert_eq!(selection(0).row_count(), count(0) as usize);
    let all_count = count(0);
    window.invoke_files_change_selection(0, i32::MAX, FileSelectionAction::Toggle);
    assert_eq!(count(0), all_count);
    window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
    assert_eq!(count(0), 0);
    assert!(!selection(0).iter().any(|value| value));
    window.invoke_files_change_selection(1, -1, FileSelectionAction::Clear);
    assert_eq!(count(1), 0);

    // Filtering clears a hidden selection. Select all and copy use only
    // matching source entries even after a change in sort direction.
    window.invoke_files_select(0, bulk_one);
    window.invoke_files_filter(0, "COPY-".into(), 2);
    assert_eq!(count(0), 0);
    assert_eq!(row_of(0, "copy-b.txt"), 0);
    assert_eq!(window.get_files_left_rows().row_count(), 2);
    assert_eq!(window.get_files_right_rows().row_count(), 1);
    window.invoke_files_filter(0, "copy-".into(), 1);
    assert_eq!(row_of(0, "copy-a.txt"), 0);
    window.invoke_files_change_selection(0, -1, FileSelectionAction::All);
    assert_eq!(count(0), 2);
    assert!(window.get_files_left_copy_available());
    window.invoke_files_copy(0);
    assert!(window.get_files_copying());
    assert_eq!(
        gui.borrow().files.pending_copies.len() + usize::from(window.get_files_copying()),
        2
    );
    while window.get_files_copying() {
        applied(&mut finished).await?;
    }
    assert!(gui.borrow().files.pending_copies.is_empty());
    assert_eq!(fs::read(destination.join("copy-a.txt"))?, existing_payload);
    assert_eq!(fs::read(destination.join("copy-b.txt"))?, b"second copy");
    assert_eq!(fs::read(source.join("copy-a.txt"))?, source_payload);
    assert!(window.get_files_notice_error());

    assert!(!destination.join("bulk-01.txt").exists());
    window.invoke_files_filter(0, "".into(), 0);
    assert_eq!(count(0), 0);

    // A selection mixing a directory with files is not a batch copy.
    window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
    window.invoke_files_change_selection(0, copy_b, FileSelectionAction::Toggle);
    window.invoke_files_change_selection(
        0,
        directory_row(0, "empty-dir"),
        FileSelectionAction::Toggle,
    );
    assert_eq!(count(0), 2);
    assert!(!window.get_files_left_copy_available());
    let queued = gui.borrow().files.pending_copies.len();
    window.invoke_files_copy(0);
    assert_eq!(gui.borrow().files.pending_copies.len(), queued);
    assert!(!window.get_files_copying());

    // With 16 waiting slots and one idle active slot, 18 or more selected
    // files are rejected as a whole rather than partially queued.
    window.invoke_files_change_selection(0, -1, FileSelectionAction::All);
    let directories: Vec<i32> = window
        .get_files_left_rows()
        .iter()
        .enumerate()
        .filter(|(_, row)| row.directory)
        .map(|(index, _)| index as i32)
        .collect();
    for row in directories {
        window.invoke_files_change_selection(0, row, FileSelectionAction::Toggle);
    }
    let regular = window
        .get_files_left_rows()
        .iter()
        .filter(|row| !row.directory)
        .count();
    assert!(regular >= 18);
    assert_eq!(count(0), regular as i32);
    assert!(window.get_files_left_copy_available());
    window.invoke_files_copy(0);
    assert!(!window.get_files_copying());
    assert!(gui.borrow().files.pending_copies.is_empty());
    assert!(window.get_files_notice_error());

    // Rename needs exactly one selected entry. Two selections are refused and
    // leave no pending edit.
    window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
    assert_eq!(count(0), 0);
    window.invoke_files_change_selection(0, copy_a, FileSelectionAction::Toggle);
    window.invoke_files_change_selection(0, copy_b, FileSelectionAction::Toggle);
    assert_eq!(count(0), 2);
    window.invoke_files_entry_request(0, 2);
    assert_eq!(window.get_files_entry_action(), 0);
    assert!(gui.borrow().files.entry_change.is_none());
    if window.get_files_left_can_rename() {
        window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
        window.invoke_files_change_selection(0, copy_a, FileSelectionAction::Toggle);
        window.invoke_files_entry_request(0, 2);
        assert_eq!(window.get_files_entry_action(), 2);
        window.invoke_files_entry_cancel();
        assert_eq!(window.get_files_entry_action(), 0);
    }

    // Confirmed deletion captures the whole group. Cancel changes nothing,
    // then a second confirmation removes files and an empty directory while
    // retaining a non-empty directory and its contents. Removing one selected
    // file after the request proves later members are still processed when an
    // earlier member fails.
    window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
    window.invoke_files_filter(0, "e".into(), 2);
    let delete_a = row_of(0, "delete-a.txt");
    let delete_b = row_of(0, "delete-b.txt");
    let empty_dir = directory_row(0, "empty-dir");
    let nonempty_dir = directory_row(0, "nonempty-dir");
    for row in [delete_a, delete_b, empty_dir, nonempty_dir] {
        window.invoke_files_change_selection(0, row, FileSelectionAction::Toggle);
    }
    assert_eq!(count(0), 4);
    window.invoke_files_entry_request(0, 3);
    assert_eq!(window.get_files_entry_action(), 3);
    window.invoke_files_entry_cancel();
    assert_eq!(window.get_files_entry_action(), 0);
    assert!(source.join("delete-a.txt").is_file());
    assert!(source.join("delete-b.txt").is_file());
    assert!(source.join("empty-dir").is_dir());
    assert_eq!(fs::read(source.join("nonempty-dir/keep.txt"))?, b"keep");

    window.invoke_files_entry_request(0, 3);
    assert_eq!(window.get_files_entry_action(), 3);
    window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
    assert_eq!(count(0), 4);
    let (vanished, survivor) = if delete_a < delete_b {
        ("delete-a.txt", "delete-b.txt")
    } else {
        ("delete-b.txt", "delete-a.txt")
    };
    fs::remove_file(source.join(vanished))?;
    window.invoke_files_entry_confirm(SharedString::default());
    applied(&mut finished).await?;
    assert_eq!(window.get_files_entry_action(), 0);
    assert!(window.get_files_notice_error());
    assert!(matches!(
        gui.borrow().files.notice,
        Some(Notice::BatchDelete {
            deleted: 2,
            total: 4,
            error: Some(_),
            ..
        })
    ));
    assert!(source.join("bulk-01.txt").is_file());
    assert!(!source.join(vanished).exists());
    assert!(!source.join(survivor).exists());
    assert!(!source.join("empty-dir").exists());
    assert!(source.join("nonempty-dir").is_dir());
    assert_eq!(fs::read(source.join("nonempty-dir/keep.txt"))?, b"keep");

    assert_eq!(count(0), 0);
    assert!(!window.get_files_copying());
    assert!(window.get_files_queue_label().is_empty());
    assert!(gui.borrow().files.pending_copies.is_empty());
    assert!(gui.borrow().files.entry_change.is_none());
    assert!(!window.get_files_busy());
    Ok(())
}
