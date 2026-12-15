// SPDX-License-Identifier: GPL-3.0-only

use std::time::Duration;

use slint::{ComponentHandle, Model};
use tokio::sync::{oneshot, watch};

use crate::domain::Error;

use super::{Gui, ShellWindow, platform::smoke_log};

pub(super) const INITIAL_URI: &str =
    "content://com.android.externalstorage.documents/document/primary%3ADocuments%2FTermeraP15";

pub(crate) fn start(window: &ShellWindow, state: &Gui) -> Result<(), slint::EventLoopError> {
    if !state.borrow().files.platform.smoke_requested() {
        return Ok(());
    }
    state.borrow_mut().files.smoke_picker = true;
    let weak = window.as_weak();
    let state = state.clone();
    slint::spawn_local(async move {
        let Some(window) = weak.upgrade() else { return };
        match run(&window, &state).await {
            Ok(()) => smoke_log("PASS"),
            Err(error) => smoke_log(&format!("FAIL {error}")),
        }
    })?;
    Ok(())
}

async fn run(window: &ShellWindow, state: &Gui) -> Result<(), &'static str> {
    let mut finished = state.borrow().files.finished.subscribe();
    window.set_page(super::super::WINDOW_FILES);
    smoke_log("cancel-picker");
    window.invoke_files_pick_folder();
    applied(&mut finished).await?;
    check(
        !window.get_files_mounted(),
        "picker cancel mounted a folder",
    )?;
    check(
        window.get_files_notice().is_empty(),
        "picker cancel reported an error",
    )?;

    smoke_log("select-picker");
    window.invoke_files_pick_folder();
    applied(&mut finished).await?;
    check(window.get_files_mounted(), "selected tree did not mount")?;
    let nested = row(window, "nested").ok_or("selected tree did not contain nested folder")?;
    window.invoke_files_navigate(0, nested);
    applied(&mut finished).await?;
    check(
        window.get_files_left_rows().row_count() == 128 && window.get_files_left_more(),
        "first page was not bounded",
    )?;

    window.invoke_files_more(0);
    applied(&mut finished).await?;
    check(
        window.get_files_left_rows().row_count() == 131 && !window.get_files_left_more(),
        "second page did not finish the directory",
    )?;
    let note = row(window, "note.txt").ok_or("selected folder did not contain fixture text")?;
    window.invoke_files_select(0, note);
    window.invoke_files_preview_request(0);
    applied(&mut finished).await?;
    check(
        window.get_files_preview_ready()
            && window.get_files_preview_content() == "Termera Android fixture\n"
            && !window.get_files_preview_can_save_original(),
        "text preview differed from the fixture or exposed editing",
    )?;
    window.invoke_files_preview_close();
    window.invoke_files_up(0);
    applied(&mut finished).await?;
    check(
        row(window, "nested").is_some(),
        "parent navigation did not restore the root",
    )?;

    let nested = row(window, "nested").ok_or("root lost nested folder")?;
    window.invoke_files_select(0, nested);
    window.invoke_files_refresh(0);
    applied(&mut finished).await?;
    check(
        Some(window.get_files_left_selected()) == row(window, "nested"),
        "refresh lost the selected document",
    )?;

    let (runtime, platform, tree) = {
        let shell = state.borrow();
        let browser = &shell.files;
        let folder = browser.folder.as_ref().ok_or("root was lost")?;
        (
            browser.runtime.clone(),
            browser.platform.clone(),
            folder.location.tree.clone(),
        )
    };
    let result = runtime
        .spawn(async move {
            platform
                .preview(tree, "primary:Documents/TermeraP15-outside.txt".into())
                .await
        })
        .await
        .map_err(|_| "outside-tree request failed to run")?;
    check(
        matches!(result, Err(Error::PermissionDenied | Error::NotFound)),
        "selected grant allowed a document outside its tree",
    )?;

    // Exercise both UI error paths deterministically, without changing emulator
    // permissions globally. The final recovery goes through DocumentsUI again.
    for scope in [super::ReadScope::Picker, super::ReadScope::Current] {
        super::run(
            window,
            state,
            scope,
            |_| async { Err::<(), _>(Error::PermissionDenied) },
            |_, _, ()| unreachable!(),
        );
        applied(&mut finished).await?;
        check(window.get_files_notice_error(), "missing denial notice")?;
        if scope == super::ReadScope::Picker {
            check(
                window.get_files_mounted()
                    && Some(window.get_files_left_selected()) == row(window, "nested"),
                "denied replacement discarded the existing tree",
            )?;
        }
    }
    check(
        !window.get_files_mounted()
            && !window.get_files_local_mounted()
            && window.get_files_left_selected() == -1
            && window.get_files_left_rows().row_count() == 0
            && window.get_files_left_path().is_empty()
            && !window.get_files_left_more()
            && !window.get_files_left_up()
            && !window.get_files_left_can_preview()
            && window.get_files_preview_content().is_empty(),
        "denied active read left stale state",
    )?;
    smoke_log("recover-picker");
    window.invoke_files_pick_folder();
    applied(&mut finished).await?;
    check(
        window.get_files_mounted()
            && !window.get_files_notice_error()
            && window.get_files_left_selected() == -1
            && row(window, "nested").is_some(),
        "reselected tree did not recover cleanly",
    )
}

fn row(window: &ShellWindow, name: &str) -> Option<i32> {
    let rows = window.get_files_left_rows();
    (0..rows.row_count())
        .find(|index| rows.row_data(*index).is_some_and(|row| row.name == name))
        .map(|index| index as i32)
}

async fn applied(finished: &mut watch::Receiver<u64>) -> Result<(), &'static str> {
    let (elapsed, deadline) = oneshot::channel();
    slint::Timer::single_shot(Duration::from_secs(90), move || {
        let _ = elapsed.send(());
    });
    tokio::select! {
        changed = finished.changed() => changed.map_err(|_| "Files stopped"),
        _ = deadline => Err("Files action timed out"),
    }
}

fn check(condition: bool, message: &'static str) -> Result<(), &'static str> {
    if condition { Ok(()) } else { Err(message) }
}
