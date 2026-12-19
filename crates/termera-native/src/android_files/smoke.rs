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
    #[cfg(feature = "terminal")]
    ssh(window, state).await?;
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
    )?;
    #[cfg(feature = "terminal")]
    transfer(window, state, &mut finished).await?;
    Ok(())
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

// Only present in the emulator APK. Both servers listen on host loopback
// behind adb reverse. Verify the first public key out of band before login.
#[cfg(feature = "terminal")]
async fn ssh(window: &ShellWindow, state: &Gui) -> Result<(), &'static str> {
    use super::super::ConnectionDraft;
    use crate::terminal::visible_text;

    let pin = state
        .borrow()
        .files
        .platform
        .smoke_pin("org.termera.app.ssh_pin")
        .ok_or("missing fixture pin")?;
    check(
        state.borrow().profiles.is_empty(),
        "expected a fresh emulator",
    )?;
    window.invoke_create_connection(ConnectionDraft {
        name: "Android fixture".into(),
        address: "127.0.0.1:38222".into(),
        username: "fixture".into(),
        ..Default::default()
    });
    wait_for("save profile", || !window.get_busy()).await?;
    check(state.borrow().profiles.len() == 1, "profile not saved")?;
    window.invoke_connection_requested(0, 0);
    window.set_ssh_login_password("cancelled".into());
    window.invoke_ssh_login_cancel();
    check(
        !window.get_ssh_login_open()
            && window.get_ssh_login_password().is_empty()
            && state.borrow().ssh_prompt.is_none(),
        "cancel retained login",
    )?;

    let retry = || {
        window
            .get_panes()
            .iter()
            .any(|pane| pane.active && pane.retryable)
    };
    let contains = |marker: &str| {
        window.get_panes().iter().any(|pane| {
            pane.active
                && pane
                    .terminal_frames
                    .iter()
                    .any(|frame| visible_text(&frame).contains(marker))
        })
    };
    window.invoke_connection_requested(0, 0);
    let mut previous_pane = None;
    for (first, marker) in [(true, "中A"), (false, "新B")] {
        wait_for("host probe", || {
            !window.get_ssh_login_fingerprint().is_empty() || !window.get_ssh_login_open()
        })
        .await?;
        check(
            window.get_ssh_login_open()
                && window.get_ssh_login_fingerprint().as_str() == pin
                && window.get_ssh_login_unknown() == first
                && !window.get_ssh_login_saved()
                && window.get_ssh_login_password().is_empty(),
            "unexpected host or reused login",
        )?;
        window.set_ssh_login_password("disposable-fixture-password".into());
        window.invoke_ssh_login_connect(
            0,
            window.get_ssh_login_account(),
            window.get_ssh_login_password(),
            window.get_ssh_login_fingerprint(),
        );
        check(
            !window.get_ssh_login_open() && window.get_ssh_login_password().is_empty(),
            "submitted password not cleared",
        )?;
        wait_for("live SSH viewport", || {
            window.get_panes().iter().any(|pane| {
                pane.active && pane.state_label.is_empty() && pane.terminal_frames.row_count() > 0
            })
        })
        .await?;
        let pane = window.get_active_pane_id();
        check(
            state.borrow().workspace.sessions().count() == 1
                && window.get_tab_labels().row_count() == 1
                && previous_pane != Some(pane),
            "retry retained stale session or pane identity",
        )?;
        if let Some(old) = previous_pane {
            window.invoke_terminal_committed(old, "stale".into());
        }
        previous_pane = Some(pane);
        window.invoke_terminal_committed(pane, marker.into());
        wait_for("SSH echo", || contains(marker)).await?;
        check(
            first || (!contains("中A") && !contains("stale")),
            "previous input leaked into fresh session",
        )?;
        smoke_log(if first { "ssh-cut" } else { "ssh-rotate" });
        wait_for("disconnect state", retry).await?;
        window.invoke_terminal_session_action(window.get_active_pane_id(), true);
    }
    wait_for("reject changed key", || !window.get_ssh_login_open()).await?;
    check(
        window.get_status() == state.borrow().message("shell-ssh-fingerprint-changed")
            && state.borrow().ssh_prompt.is_none()
            && previous_pane == Some(window.get_active_pane_id())
            && retry(),
        "changed key was not rejected",
    )?;
    smoke_log("ssh-pass");
    Ok(())
}

#[cfg(feature = "terminal")]
async fn wait_for(message: &'static str, ready: impl Fn() -> bool) -> Result<(), &'static str> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !ready() {
        if std::time::Instant::now() >= deadline {
            return Err(message);
        }
        let (elapsed, next) = oneshot::channel();
        slint::Timer::single_shot(Duration::from_millis(50), move || {
            let _ = elapsed.send(());
        });
        next.await.map_err(|_| "timer stopped")?;
    }
    Ok(())
}

#[cfg(feature = "terminal")]
async fn transfer(
    window: &ShellWindow,
    state: &Gui,
    finished: &mut watch::Receiver<u64>,
) -> Result<(), &'static str> {
    use super::super::ConnectionDraft;

    smoke_log("sftp-login");
    let pin = state
        .borrow()
        .files
        .platform
        .smoke_pin("org.termera.app.sftp_pin")
        .ok_or("missing SFTP pin")?;
    window.invoke_create_connection(ConnectionDraft {
        name: "File fixture".into(),
        address: "127.0.0.1:38223".into(),
        username: "fixture".into(),
        ..Default::default()
    });
    wait_for("save SFTP profile", || !window.get_busy()).await?;
    let index = state
        .borrow()
        .profiles
        .iter()
        .position(|item| item.profile.name() == "File fixture")
        .ok_or("missing SFTP profile")? as i32;
    window.invoke_connection_requested(index, 1);
    wait_for("SFTP probe", || {
        !window.get_ssh_login_fingerprint().is_empty()
    })
    .await?;
    check(
        window.get_ssh_login_open()
            && window.get_ssh_login_unknown()
            && window.get_ssh_login_fingerprint().as_str() == pin,
        "unexpected SFTP pin",
    )?;
    window.invoke_ssh_login_connect(
        index,
        "fixture".into(),
        "disposable-fixture-password".into(),
        pin.into(),
    );
    applied(finished).await?;
    check(
        !window.get_files_remote_peer().is_empty() && window.get_files_active_side() == 1,
        "no SFTP pane",
    )?;
    let download = window
        .get_files_right_rows()
        .iter()
        .position(|entry| entry.name == "download.bin")
        .ok_or("missing download")? as i32;
    window.invoke_files_select(1, download);
    check(
        window.get_files_right_copy_available(),
        "download not offered",
    )?;
    window.invoke_files_copy(1);
    window.invoke_files_cancel();
    applied(finished).await?;
    check(
        window.get_files_notice() == state.borrow().message("files-copy-cancelled"),
        "download did not cancel",
    )?;
    window.invoke_files_copy(1);
    applied(finished).await?;
    check(
        window.get_files_notice() == state.borrow().message("files-copy-complete"),
        "download failed",
    )?;
    check(
        row(window, "download.bin").is_some(),
        "download list did not refresh",
    )?;
    let upload = row(window, "upload.bin").ok_or("missing upload")?;
    window.set_files_active_side(0);
    window.invoke_files_select(0, upload);
    check(window.get_files_left_copy_available(), "upload not offered")?;
    window.invoke_files_copy(0);
    window.invoke_files_cancel();
    applied(finished).await?;
    check(
        window.get_files_notice() == state.borrow().message("files-copy-cancelled")
            && window.get_files_left_selected() == upload,
        "upload did not cancel or lost selection",
    )?;
    window.invoke_files_copy(0);
    applied(finished).await?;
    check(
        window.get_files_notice() == state.borrow().message("files-copy-complete"),
        "upload failed",
    )?;
    window.invoke_files_copy(0);
    applied(finished).await?;
    check(
        window.get_files_notice() == state.borrow().message("files-destination-exists"),
        "duplicate upload not blocked",
    )?;

    check(
        window
            .get_files_right_rows()
            .iter()
            .any(|entry| entry.name == "upload.bin"),
        "upload absent after refresh",
    )?;
    window.invoke_files_remote_disconnect();
    check(
        window.get_files_remote_peer().is_empty()
            && window.get_files_right_rows().row_count() == 0
            && !window.get_files_left_copy_available()
            && row(window, "upload.bin").is_some(),
        "disconnect lost grant or retained remote entries",
    )
}
