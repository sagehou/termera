// SPDX-License-Identifier: GPL-3.0-only

use std::time::{Duration, Instant};

use crate::ghostty::{Error, Frame, InlineImage, Limits, SearchMatch, State, Terminal};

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
    pub rows: Vec<ViewportRow>,
    pub images: Vec<InlineImage>,
}

impl From<&Frame> for Viewport {
    fn from(frame: &Frame) -> Self {
        let rows = frame
            .rows()
            .map(|cells| {
                let mut row = ViewportRow::default();
                for (x, cell) in cells.iter().enumerate() {
                    let column = x as u16;
                    if cell.has_background() {
                        match row.backgrounds.last_mut() {
                            Some(run)
                                if run.color == cell.background
                                    && run.column + run.width == column =>
                            {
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
                row
            })
            .collect();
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
        let frame = self.terminal.copy_frame()?;
        let mut viewport = Viewport::from(&frame);
        viewport.images = self.terminal.frame_images()?;
        self.dirty = false;
        Ok(Some(viewport))
    }

    pub fn engine(&mut self) -> &mut Terminal {
        &mut self.terminal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
