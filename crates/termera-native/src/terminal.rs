// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::Cell,
    error::Error as StdError,
    rc::Rc,
    time::{Duration, Instant},
};

use slint::{Color, ComponentHandle};
use termera_terminal::{Screen, Viewport, ghostty::Limits};

use super::shell::{
    TerminalBackground, TerminalFrame, TerminalGlyph, TerminalProofWindow, TerminalRow, model,
};

const FIXTURE: &str =
    "\x1b[?2027h\x1b[1;38;2;240;245;250;48;2;24;64;92m e\u{301}界👩\u{200d}💻 \x1b[0m";

fn terminal_color([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn frame(viewport: &Viewport) -> TerminalFrame {
    TerminalFrame {
        rows: model(viewport.rows.iter().map(|row| TerminalRow {
            backgrounds: model(row.backgrounds.iter().map(|run| TerminalBackground {
                column: i32::from(run.column),
                columns: i32::from(run.width),
                color: terminal_color(run.color),
            })),
            glyphs: model(row.glyphs.iter().map(|glyph| TerminalGlyph {
                column: i32::from(glyph.column),
                columns: i32::from(glyph.width),
                content: glyph.text.as_str().into(),
                color: terminal_color(glyph.color),
                bold: glyph.bold,
            })),
        })),
        cursor_row: i32::from(viewport.state.cursor_y),
        cursor_column: i32::from(viewport.state.cursor_x),
        cursor_visible: viewport.state.cursor_visible(),
    }
}

fn fixture_frame() -> Result<TerminalFrame, Box<dyn StdError>> {
    let now = Instant::now();
    let mut screen = Screen::new(36, 10, Limits::default())?;
    screen.ingest(FIXTURE.as_bytes(), now)?;
    let viewport = screen
        .viewport(now)?
        .ok_or("terminal fixture has no viewport")?;
    Ok(frame(&viewport))
}

pub fn run_terminal_smoke() -> Result<(), Box<dyn StdError>> {
    let window = TerminalProofWindow::new()?;
    window.set_frame(fixture_frame()?);
    window.show()?;
    let completed = Rc::new(Cell::new(false));
    let observed = completed.clone();
    let weak = window.as_weak();
    slint::Timer::single_shot(Duration::from_millis(150), move || {
        if let Some(window) = weak.upgrade() {
            let snapshot = window
                .window()
                .take_snapshot()
                .expect("terminal window snapshot");
            let rendered = snapshot
                .as_slice()
                .iter()
                .filter(|pixel| [pixel.r, pixel.g, pixel.b] == [24, 64, 92])
                .count();
            assert!(
                rendered > 300,
                "ANSI color should reach the native framebuffer"
            );
            observed.set(true);
            window.hide().expect("close terminal smoke window");
        }
    });
    slint::run_event_loop()?;
    if completed.get() {
        Ok(())
    } else {
        Err("terminal window closed before verification".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn slint_rows_preserve_wide_cells_and_the_owned_cursor() {
        let frame = fixture_frame().unwrap();
        let glyphs = frame.rows.row_data(0).unwrap().glyphs;
        let wide = glyphs.iter().find(|glyph| glyph.content == "界").unwrap();
        let emoji = glyphs
            .iter()
            .find(|glyph| glyph.content == "👩\u{200d}💻")
            .unwrap();
        assert_eq!((wide.column, wide.columns), (2, 2));
        assert_eq!((emoji.column, emoji.columns), (4, 2));
        assert!(wide.bold);
        assert_eq!(frame.cursor_column, 7);
    }
}
