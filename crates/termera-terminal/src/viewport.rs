// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::ghostty::{
    Cell, ColorDefaults, Error, Frame, InlineImage, Limits, SearchMatch, State, Terminal,
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackgroundRun {
    pub column: u16,
    pub width: u16,
    pub color: [u8; 3],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Glyph {
    pub column: u16,
    pub width: u8,
    pub text: String,
    pub color: [u8; 3],
    pub bold: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ViewportRow {
    pub backgrounds: Vec<BackgroundRun>,
    pub glyphs: Vec<Glyph>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Viewport {
    pub state: State,
    pub rows: Vec<Arc<ViewportRow>>,
    pub images: Vec<InlineImage>,
}

// A scrolling viewport invalidates the entire Ghostty render state. Read
// every such row, but reuse the strings and row models when all displayed
// attributes still match. A row id by itself never proves equality here.
fn matches_cells(row: &ViewportRow, cells: &[Cell]) -> bool {
    let mut runs = row.backgrounds.iter().peekable();
    let mut glyphs = row.glyphs.iter();
    for (index, cell) in cells.iter().enumerate() {
        let x = index as u16;
        let background = if let Some(run) = runs.peek().filter(|run| run.column <= x) {
            let color = run.color;
            if x + 1 == run.column + run.width {
                runs.next();
            }
            Some(color)
        } else {
            None
        };
        if background != cell.has_background().then_some(cell.background) {
            return false;
        }
        if cell.width > 0 && cell.has_text() {
            let Some(glyph) = glyphs.next() else {
                return false;
            };
            if glyph.column != x
                || glyph.width != cell.width
                || glyph.bold != cell.bold()
                || glyph.color != cell.foreground
                || !cell.text_matches(&glyph.text)
            {
                return false;
            }
        }
    }
    glyphs.next().is_none() && runs.next().is_none()
}

fn decode_row(cells: &[Cell]) -> Arc<ViewportRow> {
    let mut row = ViewportRow::default();
    for (x, cell) in cells.iter().enumerate() {
        let column = x as u16;
        if cell.has_background() {
            match row.backgrounds.last_mut() {
                Some(run) if run.color == cell.background && run.column + run.width == column => {
                    run.width += 1
                }
                _ => row.backgrounds.push(BackgroundRun {
                    column,
                    width: 1,
                    color: cell.background,
                }),
            }
        }
        if cell.width > 0 {
            let text: String = cell.text().collect();
            if !text.is_empty() {
                row.glyphs.push(Glyph {
                    column,
                    width: cell.width,
                    text,
                    color: cell.foreground,
                    bold: cell.bold(),
                });
            }
        }
    }
    Arc::new(row)
}

impl From<&Frame> for Viewport {
    fn from(frame: &Frame) -> Self {
        let rows = frame.rows().map(decode_row).collect();

        Self {
            state: frame.state(),
            rows,
            images: Vec::new(),
        }
    }
}

/// Builds complete render data on the thread that owns the terminal engine.
/// The client can keep one viewport after detaching or switch to a newer one.
pub struct Screen {
    terminal: Terminal,
    // Keep only the current visible rows, shared with subscribers.
    previous: HashMap<[u64; 2], Arc<ViewportRow>>,
    synchronized_since: Option<Instant>,
    dirty: bool,
    cell_size: [u32; 2],
}

impl Screen {
    pub fn new(columns: u16, rows: u16, limits: Limits) -> Result<Self, Error> {
        let mut terminal = Terminal::new(columns, rows, limits)?;
        terminal.resize(columns, rows, 9, 18)?;
        Ok(Self {
            terminal,
            previous: HashMap::new(),
            synchronized_since: None,
            dirty: true,
            cell_size: [9, 18],
        })
    }

    pub fn ingest(&mut self, bytes: &[u8], now: Instant) -> Result<Vec<u8>, Error> {
        let result = self.terminal.feed(bytes);
        self.dirty = true;
        if self.terminal.dec_mode(2026)? {
            self.synchronized_since.get_or_insert(now);
        } else {
            self.synchronized_since = None;
        }
        result
    }

    pub fn set_colors(&mut self, colors: ColorDefaults) -> Result<(), Error> {
        self.previous.clear();
        self.dirty = true;
        self.terminal.set_colors(colors)
    }

    pub fn cell_size(&self) -> [u32; 2] {
        self.cell_size
    }

    pub fn resize(
        &mut self,
        columns: u16,
        rows: u16,
        cell_width: u32,
        cell_height: u32,
    ) -> Result<Vec<u8>, Error> {
        let state = self.terminal.state()?;
        if (state.cols, state.rows) == (columns, rows)
            && self.cell_size == [cell_width, cell_height]
        {
            // The fixed-size viewport normally sees repeated layout notifications.
            return Ok(Vec::new());
        }
        let replies = self
            .terminal
            .resize(columns, rows, cell_width, cell_height)?;
        self.cell_size = [cell_width, cell_height];
        self.dirty = true;
        Ok(replies)
    }

    pub fn scroll(&mut self, delta: i32, prompts: bool) -> Result<(), Error> {
        self.terminal.scroll(delta, prompts)?;
        self.dirty = true;
        Ok(())
    }

    pub fn find_next(&mut self, needle: &str) -> Result<Option<SearchMatch>, Error> {
        let found = self.terminal.find_next(needle)?;
        self.dirty |= found.is_some();
        Ok(found)
    }

    /// Use as the wakeup deadline if no more terminal bytes arrive.
    pub fn synchronized_deadline(&self) -> Option<Instant> {
        self.dirty
            .then_some(self.synchronized_since)
            .flatten()
            .map(|start| start + SYNC_TIMEOUT)
    }

    #[cfg(feature = "runtime")]
    pub(crate) fn next_frame(&self, earliest: Instant) -> Option<Instant> {
        self.dirty.then(|| {
            self.synchronized_deadline()
                .map_or(earliest, |deadline| deadline.max(earliest))
        })
    }

    pub fn viewport(&mut self, now: Instant) -> Result<Option<Viewport>, Error> {
        if !self.dirty
            || self
                .synchronized_deadline()
                .is_some_and(|deadline| now < deadline)
        {
            return Ok(None);
        }
        // An error can occur after consuming dirty flags. Drop the old
        // identities before any fallible operation so a retry fully decodes.
        let mut previous = std::mem::take(&mut self.previous);
        let (state, rendered) = self.terminal.render_rows(
            |id| previous.remove(&id),
            |cells, cached| {
                cached
                    .filter(|row| matches_cells(row, cells))
                    .unwrap_or_else(|| decode_row(cells))
            },
        )?;
        let images = self.terminal.frame_images()?;
        previous.clear();
        let rows = rendered
            .into_iter()
            .map(|(id, row)| {
                previous.insert(id, row.clone());
                row
            })
            .collect();
        self.previous = previous;
        self.dirty = false;
        Ok(Some(Viewport {
            state,
            rows,
            images,
        }))
    }

    /// Encoding input and querying dimensions never advance render state.
    #[cfg(feature = "runtime")]
    pub(crate) fn input_engine(&mut self) -> &mut Terminal {
        &mut self.terminal
    }

    pub fn engine(&mut self) -> &mut Terminal {
        // Raw frame and image queries can advance the render state.
        self.previous.clear();
        &mut self.terminal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recolors_idle_rows_without_touching_truecolor_or_replaying_input() {
        let now = Instant::now();
        let mut screen = Screen::new(24, 4, Limits::default()).unwrap();
        screen
            .ingest(b"a\x1b[31mb\x1b[38;2;7;8;9mc\x1b[0;7md", now)
            .unwrap();
        let original = screen.viewport(now).unwrap().unwrap();
        for value in [33, 200] {
            let colors = ColorDefaults {
                foreground: [value, 1, 2],
                background: [3, 4, value],
                cursor: [255; 3],
                ansi: [[5, value, 6]; 16],
            };
            screen.set_colors(colors).unwrap();
            let updated = screen.viewport(now).unwrap().unwrap();
            assert_eq!(updated.state, original.state);
            let row = &updated.rows[0];
            assert_eq!(row.glyphs[0].color, colors.foreground);
            assert_eq!(row.glyphs[1].color, colors.ansi[1]);
            assert_eq!(row.glyphs[2].color, [7, 8, 9]);
            assert_eq!(row.glyphs[3].color, colors.background);
            assert_eq!(row.backgrounds[0].color, colors.foreground);
            assert!(screen.viewport(now).unwrap().is_none());
        }
    }

    #[test]
    fn scrolling_reuses_moved_rows_only_after_comparing_fresh_cells() {
        let now = Instant::now();
        let mut screen = Screen::new(40, 5, Limits::default()).unwrap();
        screen
            .ingest("0\r\n1 界\r\n\x1b[42m2  \x1b[0m\r\n3\r\n4".as_bytes(), now)
            .unwrap();
        let before = screen.viewport(now).unwrap().unwrap();
        screen.ingest(b"\r\n5\x1b[3;1H\x1b[1m3", now).unwrap();
        let after = screen.viewport(now).unwrap().unwrap();
        assert!(Arc::ptr_eq(&before.rows[1], &after.rows[0]));
        assert!(Arc::ptr_eq(&before.rows[2], &after.rows[1]));
        assert!(!Arc::ptr_eq(&before.rows[3], &after.rows[2]));
        assert!(after.rows[2].glyphs[0].bold);
        let expected = Viewport::from(&screen.terminal.copy_frame().unwrap());
        assert_eq!(after, expected);
    }

    #[test]
    fn incremental_rows_match_independent_full_frames_across_terminal_transitions() {
        let mut screen = Screen::new(24, 6, Limits::default()).unwrap();
        let mut reference = Screen::new(24, 6, Limits::default()).unwrap();
        let now = Instant::now();
        let compare = |screen: &mut Screen, reference: &mut Screen| {
            let actual = screen.viewport(now).unwrap().unwrap();
            let mut full = Viewport::from(&reference.terminal.copy_frame().unwrap());
            full.images = reference.terminal.frame_images().unwrap();
            assert_eq!(actual, full);
            assert_eq!(screen.previous.len(), actual.rows.len());
            actual
        };
        let mut previous: Option<Viewport> = None;
        for (index, bytes) in [
            "left\r\n\x1b[32mgreen\x1b[0m\r\nwide 界\r\nlast",
            "\rupdate",
            "\x1b[2;1H\x1b[1;41mgreen\x1b[0m",
            "\x1b[?25l\x1b[6;1H",
            "a\r\nb\r\nc\r\nd\r\n",
            "\x1b[2;5r\x1b[5;1H\r\nregion\x1b[r",
            "\x1b[?1049halt\r\ntext",
            "\x1b[2J\x1b[H界e\u{301}",
            "\x1b[?1049l",
            "\x1b]4;2;rgb:ff/40/10\x07\x1b[32mtest",
            "\x1b[?25h\x1b[0m\x1b[H",
        ]
        .into_iter()
        .enumerate()
        {
            for target in [&mut screen, &mut reference] {
                target.ingest(bytes.as_bytes(), now).unwrap();
            }
            let next = compare(&mut screen, &mut reference);
            if index == 1 {
                let prior = previous.as_ref().unwrap();
                assert!(Arc::ptr_eq(&prior.rows[0], &next.rows[0]));
                assert!(!Arc::ptr_eq(&prior.rows[3], &next.rows[3]));
            }
            previous = Some(next);
        }
        for delta in [-3, 3] {
            screen.scroll(delta, false).unwrap();
            reference.scroll(delta, false).unwrap();
            compare(&mut screen, &mut reference);
        }
        for (cols, lines) in [(10, 4), (80, 24), (24, 6)] {
            for target in [&mut screen, &mut reference] {
                target.resize(cols, lines, 9, 18).unwrap();
            }
            compare(&mut screen, &mut reference);
        }
        // A caller can consume dirty flags using a raw engine query.
        screen.ingest(b"changed", now).unwrap();
        reference.ingest(b"changed", now).unwrap();
        let _ = screen.engine().frame().unwrap();
        compare(&mut screen, &mut reference);
    }

    #[test]
    #[ignore = "diagnostic samples, explicitly run by the native workflows"]
    fn sample_viewport_updates() {
        const FRAMES: usize = 64;
        let initial = vec!["a".repeat(100); 40].join("\r\n");
        for workload in ["prompt", "scroll"] {
            let input: Vec<_> = (0..FRAMES)
                .map(|step| {
                    if workload == "prompt" {
                        format!("\r> {step:02}")
                    } else {
                        format!("\r\n{step:02} {}", "x".repeat(96))
                    }
                })
                .collect();
            for round in 0..5 {
                let mut expected = None;
                for incremental in [round % 2 == 0, round % 2 != 0] {
                    let mut screen = Screen::new(120, 40, Limits::default()).unwrap();
                    let now = Instant::now();
                    screen.ingest(initial.as_bytes(), now).unwrap();
                    let mut frame = screen.viewport(now).unwrap().unwrap();
                    let start = Instant::now();
                    for edit in &input {
                        screen.ingest(edit.as_bytes(), now).unwrap();
                        frame = if incremental {
                            screen.viewport(now).unwrap().unwrap()
                        } else {
                            let mut full = Viewport::from(&screen.terminal.copy_frame().unwrap());
                            full.images = screen.terminal.frame_images().unwrap();
                            full
                        };
                        std::hint::black_box(&frame);
                    }
                    let micros = start.elapsed().as_micros();
                    println!(
                        "VT 120x40 workload={workload} round={round} incremental={incremental} frames={FRAMES} total_us={micros}"
                    );
                    if let Some(previous) = expected {
                        assert_eq!(previous, frame);
                    }
                    expected = Some(frame);
                }
            }
        }
    }

    #[test]
    fn repeated_find_cycles_into_history_and_back_to_the_newest_match() {
        let now = Instant::now();
        let mut screen = Screen::new(20, 3, Limits::default()).unwrap();
        screen
            .ingest(b"match old\r\na\r\nb\r\nc\r\nd\r\nmatch new\r\nend", now)
            .unwrap();
        let mut find = |index, word: &str| {
            assert_eq!(
                screen.find_next("match").unwrap(),
                Some(SearchMatch { index, count: 2 })
            );
            let viewport = screen.viewport(now).unwrap().unwrap();
            assert!(viewport.rows.iter().any(|row| {
                row.glyphs
                    .iter()
                    .map(|glyph| glyph.text.as_str())
                    .collect::<String>()
                    .contains(word)
            }));
        };
        find(0, "match new");
        find(1, "match old");
        find(0, "match new");
        assert_eq!(screen.find_next("missing").unwrap(), None);
    }

    #[test]
    fn render_data_preserves_colors_and_wide_grapheme_positions() {
        let now = Instant::now();
        let mut screen = Screen::new(12, 4, Limits::default()).unwrap();
        screen
            .ingest(b"\x1b[?2027h\x1b[1;38;2;7;8;9;48;2;3;4;5m", now)
            .unwrap();
        for bytes in "e\u{301}界👩\u{200d}💻".as_bytes().chunks(2) {
            screen.ingest(bytes, now).unwrap();
        }
        let viewport = screen.viewport(now).unwrap().unwrap();
        assert_eq!(viewport.state.cursor_x, 5);
        let glyphs = &viewport.rows[0].glyphs;
        assert_eq!(
            glyphs
                .iter()
                .map(|g| (g.column, g.width, g.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, 1, "e\u{301}"), (1, 2, "界"), (3, 2, "👩\u{200d}💻")]
        );
        assert!(glyphs.iter().all(|g| g.color == [7, 8, 9] && g.bold));
        assert_eq!(
            viewport.rows[0].backgrounds[0],
            BackgroundRun {
                column: 0,
                width: 5,
                color: [3, 4, 5]
            }
        );
        assert!(screen.viewport(now).unwrap().is_none());
    }

    #[test]
    fn synchronized_output_flushes_when_released_or_the_sender_stalls() {
        let now = Instant::now();
        let mut screen = Screen::new(10, 4, Limits::default()).unwrap();
        screen.ingest(b"a", now).unwrap();
        let before = screen.viewport(now).unwrap().unwrap();
        screen.ingest(b"\x1b[?2026h\rb", now).unwrap();
        assert!(screen.viewport(now).unwrap().is_none());
        assert_eq!(screen.synchronized_deadline(), Some(now + SYNC_TIMEOUT));
        let after = screen.viewport(now + SYNC_TIMEOUT).unwrap().unwrap();
        assert_eq!(before.rows[0].glyphs[0].text, "a");
        assert_eq!(after.rows[0].glyphs[0].text, "b");
        assert!(screen.synchronized_deadline().is_none());
        screen
            .ingest(b"\x1b[?2026l\rc", now + SYNC_TIMEOUT)
            .unwrap();
        let latest = screen.viewport(now + SYNC_TIMEOUT).unwrap().unwrap();
        assert_eq!(latest.rows[0].glyphs[0].text, "c");
    }

    #[test]
    fn copies_inline_kitty_pixels_and_releases_deleted_placements() {
        let now = Instant::now();
        let mut screen = Screen::new(12, 4, Limits::default()).unwrap();
        let reply = screen
            .ingest(
                b"\x1b[2;3H\x1b_Ga=T,f=24,s=1,v=1,i=1,c=1,r=1;AP8A\x1b\\",
                now,
            )
            .unwrap();
        assert_eq!(reply, b"\x1b_Gi=1;OK\x1b\\");
        let frame = screen.viewport(now).unwrap().unwrap();
        let image = &frame.images[0];
        assert_eq!(image.cell, [2, 1]);
        assert_eq!(image.texture_size, [1, 1]);
        assert_eq!(image.pixels, [[0, 255, 0, 255]]);
        screen.ingest(b"\x1b_Ga=d,d=A\x1b\\", now).unwrap();
        assert!(screen.viewport(now).unwrap().unwrap().images.is_empty());
    }

    #[test]
    fn scrollback_uses_the_viewport_cursor_and_preserves_active_output() {
        let now = Instant::now();
        let mut screen = Screen::new(12, 4, Limits::default()).unwrap();
        screen.ingest(b"oldest\r\n", now).unwrap();
        screen.ingest(&b"middle\r\n".repeat(32), now).unwrap();
        screen.ingest(b"latest", now).unwrap();
        assert!(
            screen
                .viewport(now)
                .unwrap()
                .unwrap()
                .state
                .cursor_visible()
        );
        screen.scroll(-100, false).unwrap();
        let history = screen.viewport(now).unwrap().unwrap();
        assert_eq!(
            history.rows[0]
                .glyphs
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>(),
            "oldest"
        );
        assert!(!history.state.cursor_visible());
        screen.scroll(100, false).unwrap();
        let active = screen.viewport(now).unwrap().unwrap();
        assert!(active.state.cursor_visible());
    }

    #[test]
    fn ten_and_thirty_streams_keep_grid_memory_bounded() {
        let now = Instant::now();
        let line = b"disposable terminal output line\r\n".repeat(1024);
        for count in [10, 30] {
            let mut screens = (0..count)
                .map(|_| Screen::new(80, 24, Limits::default()).unwrap())
                .collect::<Vec<_>>();
            for screen in &mut screens {
                for _ in 0..20 {
                    screen.ingest(&line, now).unwrap();
                }
                screen.ingest(b"latest", now).unwrap();
                let viewport = screen.viewport(now).unwrap().unwrap();
                assert_eq!(viewport.rows.len(), 24);
                let (grid_memory, image_memory) = screen.engine().native_memory().unwrap();
                assert!(grid_memory <= 2 * 1024 * 1024, "{grid_memory} bytes");
                assert_eq!(image_memory, 0);
            }
        }
    }
}
