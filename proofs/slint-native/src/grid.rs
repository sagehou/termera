// SPDX-License-Identifier: GPL-3.0-only

use slint::{Rgb8Pixel, SharedPixelBuffer};

const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 12;
pub(super) const TERMINAL_FOREGROUND: [u8; 3] = [166, 237, 200];

// Original synthetic glyphs for the fixed-cell renderer test.
const GLYPHS: [[u8; 7]; 4] = [
    [
        0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
    ],
    [
        0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
    ],
    [
        0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
    ],
    [
        0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
    ],
];

pub(super) enum Grid {
    Compact,
    Dense,
}

impl Grid {
    fn cells(&self) -> (u32, u32) {
        match self {
            Self::Compact => (80, 24),
            Self::Dense => (200, 60),
        }
    }

    #[cfg(any(not(feature = "ghostty-vt"), test))]
    pub(super) fn render(&self) -> SharedPixelBuffer<Rgb8Pixel> {
        let (cols, rows) = self.cells();
        let (width, height) = (cols * CELL_WIDTH, rows * CELL_HEIGHT);
        let mut pixels = SharedPixelBuffer::new(width, height);
        let colors = [
            Rgb8Pixel {
                r: 170,
                g: 232,
                b: 218,
            },
            Rgb8Pixel {
                r: 211,
                g: 207,
                b: 250,
            },
            Rgb8Pixel {
                r: 237,
                g: 201,
                b: 144,
            },
        ];
        for (y, scanline) in pixels
            .make_mut_slice()
            .chunks_exact_mut(width as usize)
            .enumerate()
        {
            let (row, cell_y) = (y / CELL_HEIGHT as usize, y % CELL_HEIGHT as usize);
            let background = if row.is_multiple_of(2) {
                Rgb8Pixel {
                    r: 26,
                    g: 35,
                    b: 38,
                }
            } else {
                Rgb8Pixel {
                    r: 32,
                    g: 43,
                    b: 45,
                }
            };
            let (cells, _) = scanline.as_chunks_mut::<{ CELL_WIDTH as usize }>();
            for (col, cell) in cells.iter_mut().enumerate() {
                cell.fill(background);
                if (2..9).contains(&cell_y) && col % 10 < 7 {
                    let glyph_row = GLYPHS[(col + row) % GLYPHS.len()][cell_y - 2];
                    draw_glyph_row(cell, glyph_row, colors[(col / 10 + row) % colors.len()]);
                }
            }
        }
        pixels
    }
}

fn draw_glyph_row(cell: &mut [Rgb8Pixel], bits: u8, color: Rgb8Pixel) {
    for (x, pixel) in cell[1..6].iter_mut().enumerate() {
        if bits & (1 << (4 - x)) != 0 {
            *pixel = color;
        }
    }
}

#[cfg(feature = "ghostty-vt")]
pub(super) fn terminal_grids()
-> Result<[SharedPixelBuffer<Rgb8Pixel>; 2], Box<dyn std::error::Error>> {
    use termera_ghostty_vt::{Limits, Terminal};

    let (cols, rows) = Grid::Compact.cells();
    let mut term = Terminal::new(cols as u16, rows as u16, Limits::default())?;
    let [red, green, blue] = TERMINAL_FOREGROUND;
    let fixture = format!("\x1b[38;2;{red};{green};{blue};48;2;58;42;88mTERM\x1b[0m");
    term.feed(fixture.as_bytes())?;
    let compact = draw_terminal(&term.frame()?.ok_or("missing compact terminal frame")?);

    let (cols, rows) = Grid::Dense.cells();
    term.resize(cols as u16, rows as u16, CELL_WIDTH, CELL_HEIGHT)?;
    term.feed(b"\r\n\x1b[1mTERM\x1b[0m")?;
    let dense = draw_terminal(&term.frame()?.ok_or("missing dense terminal frame")?);
    Ok([compact, dense])
}

#[cfg(feature = "ghostty-vt")]
fn draw_terminal(frame: &termera_ghostty_vt::Frame) -> SharedPixelBuffer<Rgb8Pixel> {
    let state = frame.state();
    let width = u32::from(state.cols) * CELL_WIDTH;
    let mut pixels = SharedPixelBuffer::new(width, u32::from(state.rows) * CELL_HEIGHT);
    let mut scanlines = pixels.make_mut_slice().chunks_exact_mut(width as usize);
    for (y, row) in frame.rows().enumerate() {
        for (cell_y, scanline) in scanlines.by_ref().take(CELL_HEIGHT as usize).enumerate() {
            for (x, (pixels, cell)) in scanline
                .chunks_exact_mut(CELL_WIDTH as usize)
                .zip(row)
                .enumerate()
            {
                let [r, g, b] = cell.background;
                pixels.fill(Rgb8Pixel { r, g, b });
                // The proof reuses the four original bitmap glyphs. P12 owns font shaping.
                if (2..9).contains(&cell_y)
                    && let Some(glyph) = cell.text().next().and_then(|ch| {
                        ['T', 'E', 'R', 'M']
                            .iter()
                            .position(|&candidate| candidate == ch)
                    })
                {
                    let [r, g, b] = cell.foreground;
                    draw_glyph_row(pixels, GLYPHS[glyph][cell_y - 2], Rgb8Pixel { r, g, b });
                }
                if state.cursor_visible()
                    && x == usize::from(state.cursor_x)
                    && y == usize::from(state.cursor_y)
                    && cell_y == CELL_HEIGHT as usize - 1
                {
                    pixels.fill(Rgb8Pixel {
                        r: 232,
                        g: 236,
                        b: 240,
                    });
                }
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_grids_have_fixed_dimensions_and_visible_glyphs() {
        for (grid, width, height) in [(Grid::Compact, 640, 288), (Grid::Dense, 1600, 720)] {
            let pixels = grid.render();
            assert_eq!((pixels.width(), pixels.height()), (width, height));
            let all = pixels.as_slice();
            assert_ne!(all[0], all[(width * 2 + 1) as usize]);
        }
    }

    #[cfg(feature = "ghostty-vt")]
    #[test]
    fn terminal_pixels_follow_cell_colors_and_cursor_across_resize() {
        let [compact, dense] = terminal_grids().unwrap();
        for (grid, width, height, cursor_y) in [(compact, 640, 288, 11), (dense, 1600, 720, 23)] {
            assert_eq!((grid.width(), grid.height()), (width, height));
            let pixels = grid.as_slice();
            assert_eq!([pixels[0].r, pixels[0].g, pixels[0].b], [58, 42, 88]);
            let glyph = pixels[(2 * width + 1) as usize];
            assert_eq!([glyph.r, glyph.g, glyph.b], TERMINAL_FOREGROUND);
            let cursor = pixels[(cursor_y * width + 4 * CELL_WIDTH) as usize];
            assert_eq!([cursor.r, cursor.g, cursor.b], [232, 236, 240]);
        }
    }
}
