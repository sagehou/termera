// SPDX-License-Identifier: GPL-3.0-only

use std::{
    error::Error,
    io::{self, Read},
};
use termera_ghostty_vt::{Limits, MAX_BATCH, Terminal};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [expected, screen] = args.as_slice() else {
        return Err("usage: replay EXPECTED_TEXT primary|alternate".into());
    };
    if !matches!(screen.as_str(), "primary" | "alternate") {
        return Err("choose primary or alternate".into());
    }
    let mut term = Terminal::new(80, 24, Limits::default())?;
    term.resize(80, 24, 8, 12)?;
    let mut input = io::stdin().lock();
    let mut chunk = vec![0; MAX_BATCH];
    let mut total = 0;
    loop {
        let length = input.read(&mut chunk)?;
        if length == 0 {
            break;
        }
        total += length;
        if total > 1024 * 1024 {
            return Err("replay exceeds 1 MiB".into());
        }
        term.feed(&chunk[..length])?;
    }
    let frame = term
        .frame()?
        .ok_or("replay ended during a synchronized update")?;
    if frame.state().alternate_screen() != (screen == "alternate") {
        return Err("replay used an unexpected screen".into());
    }
    if !frame.rows().any(|row| {
        row.iter()
            .flat_map(|cell| cell.text())
            .collect::<String>()
            .contains(expected)
    }) {
        return Err("expected text is missing from the replay viewport".into());
    }
    Ok(())
}
