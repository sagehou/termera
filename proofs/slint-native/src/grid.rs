// SPDX-License-Identifier: GPL-3.0-only

use slint::{Rgb8Pixel, SharedPixelBuffer};

const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 12;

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
                    for (x, pixel) in cell[1..6].iter_mut().enumerate() {
                        if glyph_row & (1 << (4 - x)) != 0 {
                            *pixel = colors[(col / 10 + row) % colors.len()];
                        }
                    }
                }
            }
        }
        pixels
    }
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
}
