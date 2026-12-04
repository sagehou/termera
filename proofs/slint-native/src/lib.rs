// SPDX-License-Identifier: GPL-3.0-only

mod grid;
#[cfg(feature = "remote-desktop")]
pub mod remote_desktop;
mod rows;

use rows::FixtureRows;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{
    ComponentHandle, DataTransfer, Image, LogicalPosition, LogicalSize, ModelRc, Timer, Window,
};
use std::cell::RefCell;
use std::error::Error;
use std::rc::Rc;
use std::time::{Duration, Instant};

slint::include_modules!();

struct Proof {
    window: ProofWindow,
    tree: Rc<FixtureRows>,
    table: Rc<FixtureRows>,
}

impl Proof {
    fn new() -> Result<Self, Box<dyn Error>> {
        let window = ProofWindow::new()?;
        let tree = Rc::new(FixtureRows::tree());
        let table = Rc::new(FixtureRows::table());
        window.set_tree_rows(ModelRc::from(tree.clone()));
        window.set_table_rows(ModelRc::from(table.clone()));
        #[cfg(feature = "ghostty-vt")]
        let [compact, dense] = grid::terminal_grids()?;
        #[cfg(not(feature = "ghostty-vt"))]
        let [compact, dense] = [grid::Grid::Compact.render(), grid::Grid::Dense.render()];
        window.set_compact_grid(Image::from_rgb8(compact));
        window.set_dense_grid(Image::from_rgb8(dense));

        let tree_callback = tree.clone();
        window.on_toggle_group(move |group| tree_callback.toggle_group(group));
        window.on_transfer_from_text(|text| {
            let mut data = DataTransfer::default();
            data.set_plain_text(text);
            data
        });
        window.on_can_copy_text(|transfer| transfer.has_plain_text());
        window.on_text_from_transfer(|transfer| transfer.plain_text().unwrap_or_default());

        #[cfg(not(target_os = "android"))]
        add_inspector(&window);

        Ok(Self {
            window,
            tree,
            table,
        })
    }

    fn snapshot(&self, label: &str, terminal: bool) -> Result<(), Box<dyn Error>> {
        let start = Instant::now();
        let pixels = self.window.window().take_snapshot()?;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let (width, height) = (pixels.width(), pixels.height());
        check(width > 0 && height > 0, "snapshot is empty")?;
        if cfg!(feature = "ghostty-vt") && terminal {
            check(
                pixels
                    .as_slice()
                    .iter()
                    .any(|p| [p.r, p.g, p.b] == grid::TERMINAL_FOREGROUND),
                "snapshot is missing the styled Ghostty glyphs",
            )?;
        }
        eprintln!("{label}: {width}x{height} snapshot_ms={ms:.2}");
        Ok(())
    }

    fn check_window(&self) -> Result<(), Box<dyn Error>> {
        let app = &self.window;
        let window = app.window();
        let native = window.size().to_logical(window.scale_factor());
        self.snapshot("80x24 grid", true)?;

        let size = LogicalSize::new(native.width.max(960.0), native.height);
        // Test divider geometry even when the hosted window cannot use the preferred size.
        window.dispatch_event_with_result(WindowEvent::Resized { size })?;
        let sidebar = app.get_sidebar_width();
        drag_divider(window, LogicalPosition::new(sidebar + 3.0, 100.0))?;
        check(
            app.get_sidebar_width() > sidebar + 20.0,
            "sidebar divider did not resize",
        )?;

        app.set_split_workspace(true);
        check(app.get_split_visible(), "split did not activate")?;
        let pane_width = app.get_terminal_pane_width();
        drag_divider(
            window,
            LogicalPosition::new(app.get_pane_divider_x(), app.get_pane_divider_y()),
        )?;
        check(
            app.get_terminal_pane_width() > pane_width + 20.0,
            "workspace divider did not resize",
        )?;

        let sidebar = app.get_sidebar_width();
        let pane_width = app.get_terminal_pane_width();
        window.dispatch_event_with_result(WindowEvent::Resized {
            size: LogicalSize::new(420.0, size.height),
        })?;
        check(
            app.get_compact_layout() && !app.get_split_visible(),
            "narrow layout did not activate",
        )?;
        window.dispatch_event_with_result(WindowEvent::Resized { size })?;
        check(
            app.get_split_visible()
                && (app.get_sidebar_width() - sidebar).abs() < 1.0
                && (app.get_terminal_pane_width() - pane_width).abs() < 1.0,
            "wide layout did not restore both divider positions",
        )?;
        app.set_split_workspace(false);

        // Snapshot only at the actual framebuffer size.
        window.dispatch_event_with_result(WindowEvent::Resized { size: native })?;
        app.invoke_focus_fixture_input();
        window.dispatch_event_with_result(WindowEvent::KeyPressed {
            text: "測試".into(),
        })?;
        check(
            app.get_input_text() == "測試",
            "focused input lost committed text",
        )?;
        for event in [
            WindowEvent::KeyPressed {
                text: Key::F6.into(),
            },
            WindowEvent::KeyReleased {
                text: Key::F6.into(),
            },
        ] {
            window.dispatch_event_with_result(event)?;
        }
        check(app.get_show_table(), "F6 did not switch to the table")?;

        app.invoke_jump_to_last_row();
        self.snapshot("100000-row table", false)?;
        check(
            app.get_table_selection() == 99_999 && app.get_table_offset() < -1_000_000.0,
            "table did not jump to the end",
        )?;
        check(
            self.tree.reads() > 0 && self.tree.reads() < 2_000,
            "tree delegates exceeded the expected view size",
        )?;
        check(
            self.table.reads() > 0 && self.table.reads() < 2_000,
            "table delegates exceeded the expected view size",
        )?;
        eprintln!(
            "row_reads tree={} table={}",
            self.tree.reads(),
            self.table.reads()
        );

        app.set_show_table(false);
        app.set_use_dense_grid(true);
        self.snapshot("200x60 grid", true)?;
        Ok(())
    }

    fn smoke(self) -> Result<(), Box<dyn Error>> {
        self.window.show()?;
        self.window
            .window()
            .set_size(LogicalSize::new(960.0, 600.0));
        let outcome = Rc::new(RefCell::new(None));
        let completed = outcome.clone();
        Timer::single_shot(Duration::from_millis(250), move || {
            let result = self.check_window();
            let close = self.window.hide();
            *completed.borrow_mut() = Some(result.and(close.map_err(Into::into)));
        });
        slint::run_event_loop()?;
        outcome
            .borrow_mut()
            .take()
            .ok_or("window closed before the smoke test finished")?
    }
}

fn drag_divider(window: &Window, handle: LogicalPosition) -> Result<(), slint::PlatformError> {
    let moved = LogicalPosition::new(handle.x + 40.0, handle.y);
    window.dispatch_event_with_result(WindowEvent::PointerPressed {
        position: handle,
        button: PointerEventButton::Left,
    })?;
    window.dispatch_event_with_result(WindowEvent::PointerMoved { position: moved })?;
    window.dispatch_event_with_result(WindowEvent::PointerReleased {
        position: moved,
        button: PointerEventButton::Left,
    })?;
    Ok(())
}

fn check(passed: bool, message: &str) -> Result<(), Box<dyn Error>> {
    if passed { Ok(()) } else { Err(message.into()) }
}

#[cfg(not(target_os = "android"))]
fn add_inspector(window: &ProofWindow) {
    use slint::CloseRequestResponse;

    window.set_can_open_inspector(true);
    let inspector = Rc::new(RefCell::<Option<InspectorWindow>>::new(None));
    let on_open = inspector.clone();
    let weak = window.as_weak();
    window.on_open_inspector(move || {
        let Some(window) = weak.upgrade() else { return };
        let open = || -> Result<(), slint::PlatformError> {
            let mut inspector = on_open.borrow_mut();
            if inspector.is_none() {
                *inspector = Some(InspectorWindow::new()?);
            }
            if let Some(inspector) = inspector.as_ref() {
                inspector.set_selected_resource(window.get_selected_resource());
                inspector.show()?;
            }
            Ok(())
        };
        if open().is_err() {
            window.set_inspector_failed(true);
        }
    });
    window.window().on_close_requested(move || {
        if let Some(inspector) = inspector.borrow().as_ref() {
            let _ = inspector.hide();
        }
        CloseRequestResponse::HideWindow
    });
}

pub fn run(smoke: bool) -> Result<(), Box<dyn Error>> {
    let proof = Proof::new()?;
    if smoke {
        proof.smoke()
    } else {
        Ok(proof.window.run()?)
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("initialize Slint Android backend");
    run(false).expect("run Slint proof");
}
