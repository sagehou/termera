// SPDX-License-Identifier: GPL-3.0-only

//! P22 terminal output, scrollback and resize regression.

use std::time::{Duration, Instant};

use termera_terminal::{Screen, ghostty::Limits};

fn line() -> String {
    format!("{}\r\n", "0123456789".repeat(8))
}

fn assert_native_memory_bounded(screen: &mut Screen) {
    let (grid_bytes, image_bytes) = screen.engine().native_memory().unwrap();
    assert!(grid_bytes <= 8 * 1024 * 1024);
    assert_eq!(image_bytes, 0);
}

#[test]
fn high_volume_output_and_resize_stay_inside_the_scrollback_budget() {
    let limits = Limits {
        scrollback_bytes: 1024 * 1024,
        scrollback_lines: 500,
    };
    let mut screen = Screen::new(80, 24, limits).unwrap();
    let line = line();
    let now = Instant::now();

    // An 8 MiB stream is larger than the byte and line budgets.
    for _ in 0..100_000 {
        screen.ingest(line.as_bytes(), now).unwrap();
    }
    let state = screen.engine().state().unwrap();
    assert_eq!((state.cols, state.rows), (80, 24));
    assert!(state.history_rows <= limits.scrollback_lines);
    let viewport = screen
        .viewport(now + Duration::from_secs(1))
        .unwrap()
        .unwrap();
    assert!(viewport.rows.len() <= 24);
    assert_native_memory_bounded(&mut screen);

    // Alternate geometry; reflow must not bypass the bounded history.
    for (index, (columns, rows)) in [(200, 60), (80, 24)]
        .into_iter()
        .cycle()
        .take(40)
        .enumerate()
    {
        screen.resize(columns, rows, 9, 18).unwrap();
        screen
            .ingest(line.as_bytes(), now + Duration::from_secs(index as u64 + 2))
            .unwrap();
        let state = screen.engine().state().unwrap();
        assert_eq!((state.cols, state.rows), (columns, rows));
        assert!(state.history_rows <= limits.scrollback_lines);
    }

    let state = screen.engine().state().unwrap();
    assert_eq!((state.cols, state.rows), (80, 24));
    assert!(state.history_rows <= limits.scrollback_lines);
    let viewport = screen
        .viewport(now + Duration::from_secs(60))
        .unwrap()
        .unwrap();
    assert!(viewport.rows.len() <= 24);
    assert_native_memory_bounded(&mut screen);
}
