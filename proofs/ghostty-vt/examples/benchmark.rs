// SPDX-License-Identifier: GPL-3.0-only

use std::{error::Error, hint::black_box, time::Instant};
use termera_ghostty_vt::{Limits, MAX_BATCH, Terminal};

const CHUNKS: usize = 256;

fn main() -> Result<(), Box<dyn Error>> {
    let line = b"\x1b[32mTERMERA synthetic terminal throughput fixture\x1b[0m\r\n";
    let batch = line.repeat(MAX_BATCH / line.len());
    let bytes = CHUNKS * batch.len();
    let limits = Limits::default();
    println!(
        "sample,bytes,feed_mib_s,mean_resize_ms,mean_frame_ms,history_rows,grid_bytes,image_bytes"
    );
    for sample in 1..=3 {
        let mut terminal = Terminal::new(80, 24, limits)?;
        let start = Instant::now();
        for _ in 0..CHUNKS {
            black_box(terminal.feed(&batch)?);
        }
        let throughput = bytes as f64 / (1024.0 * 1024.0) / start.elapsed().as_secs_f64();
        let mut resize = std::time::Duration::ZERO;
        let mut frame = std::time::Duration::ZERO;
        for (cols, rows) in [(200, 60), (80, 24)].into_iter().cycle().take(40) {
            let start = Instant::now();
            black_box(terminal.resize(cols, rows, 8, 12)?);
            resize += start.elapsed();
            let start = Instant::now();
            black_box(terminal.frame()?);
            frame += start.elapsed();
        }
        let (grid, images) = terminal.native_memory()?;
        println!(
            "{sample},{bytes},{throughput:.2},{:.4},{:.4},{},{grid},{images}",
            resize.as_secs_f64() * 25.0,
            frame.as_secs_f64() * 25.0,
            terminal.state()?.history_rows
        );
    }
    Ok(())
}
