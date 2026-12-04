// SPDX-License-Identifier: GPL-3.0-only

use std::{fs, path::Path};

use slint::{Model, SharedString};

use super::super::FileSelectionAction;
use super::{Gui, ShellWindow, WINDOW_FILES, applied};

const TEXT_LIMIT: usize = 64 * 1024;

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .expect("fixture directory")
        .map(|entry| {
            entry
                .expect("fixture entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Exercise single-file UTF-8 previews and saved copies through the generated
/// Slint callbacks. The disposable fixture leaves no preview task running.
pub(super) async fn run(window: &ShellWindow, gui: &Gui) -> Result<(), Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let shared = fixture.path().join("shared");
    fs::create_dir(&shared)?;
    fs::create_dir(shared.join("nested"))?;

    let original = "第一行\t含制表符\r\nsecond line\n";
    let edited = "edited\tcopy\r\n第二行\n";
    fs::write(shared.join("report.txt"), original)?;
    fs::write(shared.join("existing.txt"), b"keep existing")?;
    fs::write(shared.join("binary.bin"), b"plain\0binary")?;
    fs::write(shared.join("invalid-utf8.bin"), [0xff, 0xfe, 0xfd])?;
    let unit = "数".repeat((TEXT_LIMIT - 1) / 3);
    let exact = format!("{unit}a");
    let over = format!("{unit}ab");
    assert_eq!(exact.len(), TEXT_LIMIT);
    assert_eq!(over.len(), TEXT_LIMIT + 1);
    assert!(exact.chars().count() < TEXT_LIMIT);
    fs::write(shared.join("exact.txt"), &exact)?;
    fs::write(shared.join("over.txt"), &over)?;

    let baseline = names(&shared);
    let mut finished = gui.borrow().files.finished.subscribe();
    window.set_page(WINDOW_FILES);
    window.invoke_files_mount(fixture.path().to_string_lossy().as_ref().into());
    applied(&mut finished).await?;
    assert!(window.get_files_mounted());
    assert!(!window.get_files_busy());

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
    let can_preview = |side: usize| {
        if side == 0 {
            window.get_files_left_can_preview()
        } else {
            window.get_files_right_can_preview()
        }
    };

    window.invoke_files_navigate(0, directory_row(0, "shared"));
    applied(&mut finished).await?;
    window.invoke_files_navigate(1, directory_row(1, "shared"));
    applied(&mut finished).await?;
    assert_eq!(window.get_files_left_path(), window.get_files_right_path());
    assert!(!window.get_files_busy());

    // A directory, a multi-selection, or an invalid pane cannot be previewed.
    window.invoke_files_select(0, directory_row(0, "nested"));
    assert!(!can_preview(0));
    window.invoke_files_preview_request(0);
    assert!(!window.get_files_preview_open());

    let report = row_of(0, "report.txt");
    window.invoke_files_select(0, report);
    assert!(can_preview(0));
    window.invoke_files_change_selection(0, row_of(0, "existing.txt"), FileSelectionAction::Toggle);
    assert!(!can_preview(0));
    window.invoke_files_preview_request(0);
    assert!(!window.get_files_preview_open());
    window.invoke_files_preview_request(-1);
    window.invoke_files_preview_request(2);
    assert!(!window.get_files_preview_open());

    window.invoke_files_change_selection(0, -1, FileSelectionAction::Clear);
    window.invoke_files_select(0, report);
    assert!(can_preview(0));
    window.invoke_files_select(1, row_of(1, "existing.txt"));
    assert!(can_preview(1));

    // Opening a text file fills the preview from the original handle.
    window.invoke_files_preview_request(0);
    assert!(window.get_files_preview_open());
    assert!(!window.get_files_preview_ready());
    assert_eq!(window.get_files_preview_title().as_str(), "report.txt");
    applied(&mut finished).await?;
    assert!(window.get_files_preview_open());
    assert!(window.get_files_preview_ready());
    assert!(window.get_files_preview_can_save_original());
    assert_eq!(window.get_files_preview_title().as_str(), "report.txt");
    assert_eq!(window.get_files_preview_content().as_str(), original);
    assert!(window.get_files_notice().is_empty());
    assert!(!window.get_files_notice_error());
    assert_eq!(names(&shared), baseline);

    // A failed save keeps the draft and the editor open. Publishing never
    // overwrites the previewed file or another existing target.
    window.set_files_preview_editing(true);
    assert!(window.get_files_preview_editing());
    window.set_files_preview_content(edited.into());
    window.invoke_files_preview_save("report.txt".into(), edited.into());
    applied(&mut finished).await?;
    assert!(window.get_files_preview_open());
    assert!(window.get_files_preview_ready());
    assert!(window.get_files_preview_editing());
    assert_eq!(window.get_files_preview_content().as_str(), edited);
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-entry-name-taken")
    );
    assert!(window.get_files_notice_error());
    assert_eq!(fs::read(shared.join("report.txt"))?, original.as_bytes());
    assert_eq!(names(&shared), baseline);

    window.invoke_files_preview_save("existing.txt".into(), edited.into());
    applied(&mut finished).await?;
    assert!(window.get_files_preview_open());
    assert!(window.get_files_preview_ready());
    assert!(window.get_files_preview_editing());
    assert_eq!(window.get_files_preview_content().as_str(), edited);
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-entry-name-taken")
    );
    assert_eq!(fs::read(shared.join("existing.txt"))?, b"keep existing");
    assert_eq!(names(&shared), baseline);

    // A path, an empty name, or a separator is not a single filename.
    for invalid in [
        "",
        ".",
        "..",
        "../escape.txt",
        "nested/copy.txt",
        "/copy.txt",
    ] {
        window.invoke_files_preview_save(invalid.into(), edited.into());
        assert!(window.get_files_preview_open());
        assert!(window.get_files_preview_ready());
        assert!(window.get_files_preview_editing());
        assert_eq!(window.get_files_preview_content().as_str(), edited);
        assert_eq!(
            window.get_files_notice(),
            gui.borrow().message("files-entry-invalid-name")
        );
        assert!(window.get_files_notice_error());
    }
    assert!(!fixture.path().join("escape.txt").exists());
    assert_eq!(names(&shared), baseline);

    // Draft text above the byte limit is refused before any write.
    let too_large = over.clone();
    window.set_files_preview_content(too_large.as_str().into());
    window.invoke_files_preview_save("too-large-copy.txt".into(), too_large.as_str().into());
    assert!(window.get_files_preview_open());
    assert!(window.get_files_preview_ready());
    assert!(window.get_files_preview_editing());
    assert_eq!(window.get_files_preview_content().as_str(), too_large);
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-preview-too-large")
    );
    assert!(window.get_files_notice_error());
    assert!(!shared.join("too-large-copy.txt").exists());
    assert_eq!(names(&shared), baseline);

    // Saving a renamed copy leaves the source intact, closes and clears the
    // preview, and refreshes both panes showing the shared directory.
    window.set_files_preview_content(edited.into());
    window.invoke_files_preview_save("report-copy.txt".into(), edited.into());
    applied(&mut finished).await?;
    assert!(!window.get_files_preview_open());
    assert!(!window.get_files_preview_ready());
    assert!(!window.get_files_preview_editing());
    assert!(window.get_files_preview_title().is_empty());
    assert!(window.get_files_preview_content().is_empty());
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-preview-saved")
    );
    assert!(!window.get_files_notice_error());
    assert_eq!(fs::read(shared.join("report.txt"))?, original.as_bytes());
    assert_eq!(fs::read(shared.join("report-copy.txt"))?, edited.as_bytes());
    let mut saved = baseline.clone();
    saved.push("report-copy.txt".into());
    saved.sort();
    assert_eq!(names(&shared), saved);
    for side in 0..2 {
        let rows = if side == 0 {
            window.get_files_left_rows()
        } else {
            window.get_files_right_rows()
        };
        assert!(rows.iter().any(|row| row.name == "report.txt"));
        assert!(rows.iter().any(|row| row.name == "report-copy.txt"));
    }

    // Binary data, including an embedded NUL or invalid UTF-8, is refused and
    // closes the preview.
    window.invoke_files_select(0, row_of(0, "binary.bin"));
    assert!(can_preview(0));
    window.invoke_files_preview_request(0);
    applied(&mut finished).await?;
    assert!(!window.get_files_preview_open());
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-preview-not-text")
    );
    assert!(window.get_files_notice_error());
    assert_eq!(names(&shared), saved);

    window.invoke_files_select(0, row_of(0, "invalid-utf8.bin"));
    window.invoke_files_preview_request(0);
    applied(&mut finished).await?;
    assert!(!window.get_files_preview_open());
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-preview-not-text")
    );
    assert!(window.get_files_notice_error());

    // Exactly 64 KiB is readable; one byte more is refused. Closing a ready
    // preview clears its title and content.
    window.invoke_files_select(1, row_of(1, "exact.txt"));
    assert!(can_preview(1));
    window.invoke_files_preview_request(1);
    applied(&mut finished).await?;
    assert!(window.get_files_preview_open());
    assert!(window.get_files_preview_ready());
    assert_eq!(window.get_files_preview_title().as_str(), "exact.txt");
    assert_eq!(window.get_files_preview_content().as_str(), exact);
    window.invoke_files_preview_close();
    assert!(!window.get_files_preview_open());
    assert!(!window.get_files_preview_ready());
    assert!(!window.get_files_preview_editing());
    assert!(window.get_files_preview_title().is_empty());
    assert!(window.get_files_preview_content().is_empty());
    assert!(window.get_files_notice().is_empty());

    window.invoke_files_select(0, row_of(0, "over.txt"));
    window.invoke_files_preview_request(0);
    applied(&mut finished).await?;
    assert!(!window.get_files_preview_open());
    assert_eq!(
        window.get_files_notice(),
        gui.borrow().message("files-preview-too-large")
    );
    assert!(window.get_files_notice_error());
    assert_eq!(names(&shared), saved);

    // Closing while the read is in flight cancels it without reopening the
    // preview or creating another entry.
    let before_cancel = names(&shared);
    window.invoke_files_select(0, row_of(0, "report.txt"));
    window.invoke_files_preview_request(0);
    assert!(window.get_files_preview_open());
    assert!(!window.get_files_preview_ready());
    window.invoke_files_preview_close();
    assert!(!window.get_files_preview_open());
    assert!(window.get_files_preview_content().is_empty());
    applied(&mut finished).await?;
    assert!(!window.get_files_preview_open());
    assert!(!window.get_files_preview_ready());
    assert!(!window.get_files_preview_editing());
    assert!(window.get_files_preview_title().is_empty());
    assert!(window.get_files_preview_content().is_empty());
    assert!(window.get_files_notice().is_empty());
    assert_eq!(names(&shared), before_cancel);

    {
        let original_path = shared.join("report.txt");
        window.invoke_files_preview_request(0);
        applied(&mut finished).await?;
        assert!(window.get_files_preview_can_save_original());
        window.set_files_preview_editing(true);
        window.set_files_preview_content(edited.into());
        let external = "External update\n";
        fs::write(&original_path, external)?;

        window.invoke_files_preview_save_original(edited.into());
        applied(&mut finished).await?;
        assert!(window.get_files_preview_editing());
        assert_eq!(window.get_files_preview_content(), edited);
        assert_eq!(
            window.get_files_notice(),
            gui.borrow().message("files-preview-original-conflict")
        );
        assert_eq!(fs::read_to_string(&original_path)?, external);
        assert_eq!(names(&shared), before_cancel);
        window.invoke_files_preview_close();

        window.invoke_files_preview_request(0);
        applied(&mut finished).await?;
        assert_eq!(window.get_files_preview_content(), external);
        window.set_files_preview_editing(true);
        window.invoke_files_preview_save_original(edited.into());
        applied(&mut finished).await?;
        assert_eq!(
            window.get_files_notice(),
            gui.borrow().message("files-preview-original-saved")
        );
        assert!(!window.get_files_notice_error());
        assert_eq!(fs::read_to_string(&original_path)?, edited);
        assert_eq!(names(&shared), before_cancel);

        let alias = shared.join("report-link.txt");
        fs::hard_link(&original_path, &alias)?;
        window.invoke_files_select(0, row_of(0, "report.txt"));
        window.invoke_files_preview_request(0);
        applied(&mut finished).await?;
        assert!(window.get_files_preview_can_save_original());
        window.set_files_preview_editing(true);
        window.set_files_preview_content("Keep this draft".into());
        window.invoke_files_preview_save_original("Keep this draft".into());
        applied(&mut finished).await?;
        assert!(!window.get_files_preview_can_save_original());
        assert!(window.get_files_preview_editing());
        assert_eq!(window.get_files_preview_content(), "Keep this draft");
        assert_eq!(
            window.get_files_notice(),
            gui.borrow().message("files-preview-original-unsupported")
        );
        assert_eq!(fs::read_to_string(&original_path)?, edited);
        assert_eq!(fs::read_to_string(&alias)?, edited);
        fs::remove_file(alias)?;
        assert_eq!(names(&shared), before_cancel);
        window.invoke_files_preview_close();
    }

    assert!(!window.get_files_busy());
    assert!(!window.get_files_copying());
    assert!(gui.borrow().files.pending_copies.is_empty());
    assert!(!window.get_files_preview_open());
    assert_eq!(window.get_files_preview_content(), SharedString::default());
    Ok(())
}
