// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::HashSet, fs, ops::ControlFlow};

use i_slint_backend_testing::ElementHandle;
use i_slint_core::{
    accessibility::AccessibleStringProperty, item_tree::ItemRc, items::AccessibleRole,
    window::WindowInner,
};
use slint::{ComponentHandle, Model, SharedString};

use super::{Gui, ShellWindow, WINDOW_FILES, applied};

/// The local directory reader returns at most this many entries per request.
const PAGE_ENTRIES: usize = 128;
/// Enough pages to make a fully materialized list visible, without a slow fixture.
const LARGE_ENTRIES: usize = 1_000;
/// Half a page leaves room for layout changes and catches a fully instantiated list.
const MAX_MATERIALIZED_ROWS: usize = PAGE_ENTRIES / 2;
const ROW_PREFIX: &str = "large-entry-";

/// Count the list-item instances the UI actually created for the fixture. This
/// walks the item tree directly instead of the accessibility tree, which hides
/// clipped rows and would therefore hide a missing ListView virtualization.
fn instantiated_rows(window: &ShellWindow) -> Vec<SharedString> {
    let component = WindowInner::from_pub(window.window()).component();
    let mut rows = Vec::new();
    let _ = ItemRc::new_root(component).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::ListItem
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && label.starts_with(ROW_PREFIX)
        {
            rows.push(label);
        }
        ControlFlow::<()>::Continue(())
    });
    rows
}

/// Exercise a large local directory through the real Files callbacks. The
/// assertions use bounded page and instance counts, not elapsed-time budgets:
/// the first page and every later page are bounded, the window still accepts
/// page changes while a request is in flight, and only viewport rows are
/// instantiated.
pub(super) async fn run(window: &ShellWindow, gui: &Gui) -> Result<(), Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let large = fixture.path().join("large");
    fs::create_dir(&large)?;
    for index in 0..LARGE_ENTRIES {
        fs::write(large.join(format!("{ROW_PREFIX}{index:04}")), [])?;
    }

    let mut finished = gui.borrow().files.finished.subscribe();
    window.set_page(WINDOW_FILES);
    window.invoke_files_mount(fixture.path().to_string_lossy().as_ref().into());
    applied(&mut finished).await?;
    assert!(window.get_files_mounted());
    if window.get_compact() {
        let label = gui.borrow().message("files-left");
        ElementHandle::find_by_accessible_label(window, label.as_str())
            .next()
            .expect("left Files pane switch")
            .invoke_accessible_default_action();
    }

    let large_row = window
        .get_files_left_rows()
        .iter()
        .position(|row| row.directory && row.name == "large")
        .expect("large fixture directory") as i32;

    window.invoke_files_navigate(0, large_row);
    assert!(window.get_files_busy());
    // Navigation reads the first bounded page in the background, so the event
    // loop can still switch pages while the request is outstanding.
    window.set_page(super::super::WINDOW_WORKSPACE);
    assert_eq!(window.get_page(), super::super::WINDOW_WORKSPACE);
    window.set_page(WINDOW_FILES);
    assert_eq!(window.get_page(), WINDOW_FILES);
    applied(&mut finished).await?;
    assert!(!window.get_files_busy());

    assert_eq!(window.get_files_left_rows().row_count(), PAGE_ENTRIES);
    assert!(window.get_files_left_more());
    window.window().take_snapshot()?;
    let first_page_rows = instantiated_rows(window);
    assert!(!first_page_rows.is_empty());
    assert!(
        first_page_rows.len() <= MAX_MATERIALIZED_ROWS,
        "the first page materialized {} row elements",
        first_page_rows.len()
    );

    window.invoke_files_select(0, 0);
    assert_eq!(window.get_files_left_selected(), 0);

    // The provider returns at most one bounded page per request. Keep the
    // request count derived from the fixture so a stuck `has_more` cannot
    // turn a regression into a hanging smoke run.
    let expected_pages = LARGE_ENTRIES.div_ceil(PAGE_ENTRIES);
    let mut loaded = PAGE_ENTRIES;
    for page in 1..expected_pages {
        assert!(
            window.get_files_left_more(),
            "page {page} should be requestable"
        );
        let expected = (LARGE_ENTRIES - loaded).min(PAGE_ENTRIES);
        window.invoke_files_more(0);
        // Paging runs on the provider runtime, but the pane stays busy until
        // the page lands. The window must still process navigation meanwhile.
        assert!(window.get_files_busy());
        if page == 1 {
            window.set_page(super::super::WINDOW_WORKSPACE);
            assert_eq!(window.get_page(), super::super::WINDOW_WORKSPACE);
            window.set_page(WINDOW_FILES);
            assert_eq!(window.get_page(), WINDOW_FILES);
        }
        applied(&mut finished).await?;
        assert!(!window.get_files_busy());
        let rows = window.get_files_left_rows();
        assert_eq!(rows.row_count(), loaded + expected);
        // Appending a bounded page keeps the existing selection cursor.
        assert_eq!(window.get_files_left_selected(), 0);
        loaded += expected;
    }
    assert_eq!(loaded, LARGE_ENTRIES);
    assert!(!window.get_files_left_more());
    let names: HashSet<_> = window
        .get_files_left_rows()
        .iter()
        .map(|row| row.name)
        .collect();
    assert_eq!(names.len(), LARGE_ENTRIES);

    window.window().take_snapshot()?;
    let top_rows = instantiated_rows(window);
    assert!(!top_rows.is_empty());
    assert!(
        top_rows.len() <= MAX_MATERIALIZED_ROWS,
        "the loaded model materialized {} row elements",
        top_rows.len()
    );
    let first_name = window
        .get_files_left_rows()
        .row_data(0)
        .expect("first loaded row")
        .name;
    assert!(top_rows.contains(&first_name));

    ElementHandle::find_by_accessible_label(window, first_name.as_str())
        .next()
        .expect("first visible Files row")
        .invoke_accessible_default_action();
    window
        .window()
        .dispatch_event_with_result(slint::platform::WindowEvent::KeyPressed {
            text: slint::platform::Key::End.into(),
        })
        .expect("dispatch End to the Files list");
    assert_eq!(window.get_files_left_selected(), (LARGE_ENTRIES - 1) as i32);
    window.window().take_snapshot()?;
    let bottom_rows = instantiated_rows(window);
    assert!(
        bottom_rows.len() <= MAX_MATERIALIZED_ROWS,
        "the scrolled viewport materialized {} row elements",
        bottom_rows.len()
    );
    let last_name = window
        .get_files_left_rows()
        .row_data(LARGE_ENTRIES - 1)
        .expect("last loaded row")
        .name;
    assert!(bottom_rows.contains(&last_name));
    assert!(!bottom_rows.contains(&first_name));

    window.invoke_files_filter(0, "NO MATCH".into(), 0);
    assert_eq!(window.get_files_left_rows().row_count(), 0);
    assert_eq!(window.get_files_left_selected(), -1);
    assert!(!window.get_files_left_copy_available());
    window.invoke_files_filter(0, "ENTRY-09".into(), 2);
    assert_eq!(window.get_files_left_rows().row_count(), 100);
    assert_eq!(
        window.get_files_left_rows().row_data(0).unwrap().name,
        "large-entry-0999"
    );
    window.window().take_snapshot()?;
    assert!(instantiated_rows(window).len() <= MAX_MATERIALIZED_ROWS);

    // Leaving and re-entering the directory starts a new bounded reader rather
    // than carrying the fully loaded model.
    window.invoke_files_up(0);
    applied(&mut finished).await?;
    assert_eq!(window.get_files_left_rows().row_count(), 1);
    window.invoke_files_navigate(0, 0);
    applied(&mut finished).await?;
    assert_eq!(window.get_files_left_rows().row_count(), PAGE_ENTRIES);
    assert!(window.get_files_left_more());

    println!("Native Files large-directory smoke passed for {LARGE_ENTRIES} entries");
    Ok(())
}
