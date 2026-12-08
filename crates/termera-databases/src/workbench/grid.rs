// SPDX-License-Identifier: GPL-3.0-only

//! A bounded, virtualized result-grid model over a forward-only [`RowSet`].
//!
//! The grid keeps a small cache of observed pages. Scrolling forward pulls the
//! next page from the database stream; scrolling back returns a cached page or
//! `not_found` when that page has already been evicted. Memory therefore stays
//! bounded even when a query returns millions of rows.

use std::{collections::VecDeque, fmt};

use termera_domain::Error;

use crate::{Column, Row, RowSet};

/// Default number of result pages retained for backward scrolling.
pub const MAX_GRID_CACHED_PAGES: usize = 16;

/// Default maximum number of rows observed by one grid. Reaching the bound
/// stops the stream and marks the grid truncated.
pub const MAX_GRID_ROWS: u64 = 65_536;

/// One observed result page. Row contents are omitted from Debug output.
#[derive(Clone, PartialEq)]
pub struct GridPage {
    index: u64,
    start_row: u64,
    rows: Vec<Row>,
    done: bool,
}

impl GridPage {
    pub const fn index(&self) -> u64 {
        self.index
    }

    pub const fn start_row(&self) -> u64 {
        self.start_row
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn into_rows(self) -> Vec<Row> {
        self.rows
    }

    pub const fn is_done(&self) -> bool {
        self.done
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl fmt::Debug for GridPage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GridPage")
            .field("index", &self.index)
            .field("start_row", &self.start_row)
            .field("rows", &self.rows.len())
            .field("done", &self.done)
            .finish()
    }
}

/// A contiguous slice of cached rows for one viewport.
#[derive(Clone, PartialEq)]
pub struct GridWindow {
    start_row: u64,
    rows: Vec<Row>,
    done: bool,
    truncated: bool,
}

impl GridWindow {
    pub const fn start_row(&self) -> u64 {
        self.start_row
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn into_rows(self) -> Vec<Row> {
        self.rows
    }

    pub const fn is_done(&self) -> bool {
        self.done
    }

    pub const fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn end_row(&self) -> u64 {
        self.start_row.saturating_add(self.rows.len() as u64)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl fmt::Debug for GridWindow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GridWindow")
            .field("start_row", &self.start_row)
            .field("rows", &self.rows.len())
            .field("done", &self.done)
            .field("truncated", &self.truncated)
            .finish()
    }
}

/// A bounded view over one query result. The grid owns the stream; dropping
/// the grid abandons an unfinished query through [`RowSet`]'s drop path.
pub struct ResultGrid {
    columns: Vec<Column>,
    rows: Option<RowSet>,
    cache: VecDeque<GridPage>,
    next_page: u64,
    loaded_rows: u64,
    done: bool,
    truncated: bool,
    max_pages: usize,
    max_rows: u64,
}

impl ResultGrid {
    pub fn new(rows: RowSet) -> Self {
        Self::with_bounds(rows, MAX_GRID_CACHED_PAGES, MAX_GRID_ROWS)
            .expect("the default grid bounds are valid")
    }

    pub fn with_bounds(rows: RowSet, max_pages: usize, max_rows: u64) -> Result<Self, Error> {
        if max_pages == 0 || max_rows == 0 {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            columns: rows.columns().to_vec(),
            rows: Some(rows),
            cache: VecDeque::new(),
            next_page: 0,
            loaded_rows: 0,
            done: false,
            truncated: false,
            max_pages,
            max_rows,
        })
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    pub fn loaded_rows(&self) -> u64 {
        self.loaded_rows
    }

    pub fn cached_pages(&self) -> usize {
        self.cache.len()
    }

    pub const fn is_done(&self) -> bool {
        self.done
    }

    pub const fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn page(&self, index: u64) -> Option<&GridPage> {
        self.cache.iter().find(|page| page.index == index)
    }

    /// Pull the next bounded page into the cache. Returns `None` when the
    /// stream is finished or the row bound was reached. A driver error ends
    /// the stream as well and is returned to the caller.
    pub async fn load_next(&mut self) -> Result<Option<&GridPage>, Error> {
        if self.done {
            return Ok(None);
        }
        loop {
            let next = match self.rows.as_mut() {
                Some(rows) => rows.next_page().await,
                None => {
                    self.done = true;
                    return Ok(None);
                }
            };
            let page = match next {
                Ok(Some(page)) => page,
                Ok(None) => {
                    self.rows = None;
                    self.done = true;
                    return Ok(None);
                }
                Err(error) => {
                    self.rows = None;
                    self.done = true;
                    return Err(error);
                }
            };
            let page_done = page.is_done();
            let mut page_rows = page.into_rows();
            if page_rows.is_empty() && !page_done {
                continue;
            }
            if page_rows.is_empty() {
                self.rows = None;
                self.done = true;
                return Ok(None);
            }

            let remaining = self.max_rows.saturating_sub(self.loaded_rows);
            if remaining == 0 || page_rows.len() as u64 > remaining {
                self.truncated = true;
                self.done = true;
                self.rows = None;
                page_rows.truncate(usize::try_from(remaining).unwrap_or(usize::MAX));
                if page_rows.is_empty() {
                    return Ok(None);
                }
            } else if page_done {
                self.rows = None;
                self.done = true;
            }

            let grid_page = GridPage {
                index: self.next_page,
                start_row: self.loaded_rows,
                rows: page_rows,
                done: self.done,
            };
            self.next_page = self.next_page.saturating_add(1);
            self.loaded_rows = self
                .loaded_rows
                .saturating_add(grid_page.rows.len() as u64);
            self.cache.push_back(grid_page);
            while self.cache.len() > self.max_pages {
                self.cache.pop_front();
            }
            return Ok(self.cache.back());
        }
    }

    /// Return up to `count` cached rows starting at `start_row`. Rows that
    /// have been evicted, or that have not been loaded yet, return
    /// `not_found`; the caller can load forward and retry.
    pub fn window(&self, start_row: u64, count: usize) -> Result<GridWindow, Error> {
        if count == 0 {
            return Ok(GridWindow {
                start_row,
                rows: Vec::new(),
                done: self.done && start_row >= self.loaded_rows,
                truncated: self.truncated,
            });
        }
        if start_row >= self.loaded_rows && self.done {
            return Ok(GridWindow {
                start_row,
                rows: Vec::new(),
                done: true,
                truncated: self.truncated,
            });
        }

        let mut started = false;
        let mut offset = 0_usize;
        let mut rows = Vec::new();
        for page in &self.cache {
            if !started {
                let page_end = page.start_row.saturating_add(page.rows.len() as u64);
                if start_row < page.start_row || start_row >= page_end {
                    continue;
                }
                started = true;
                offset = (start_row - page.start_row) as usize;
            }
            for row in page.rows.iter().skip(offset) {
                if rows.len() >= count {
                    break;
                }
                rows.push(row.clone());
            }
            offset = 0;
            if rows.len() >= count {
                break;
            }
        }
        if !started {
            return Err(Error::NotFound);
        }
        let end_row = start_row.saturating_add(rows.len() as u64);
        Ok(GridWindow {
            start_row,
            rows,
            done: self.done && end_row >= self.loaded_rows,
            truncated: self.truncated,
        })
    }

    /// Drop the cached pages and abandon an unfinished result stream.
    pub fn clear(&mut self) {
        self.rows = None;
        self.cache.clear();
        self.done = true;
    }
}

impl fmt::Debug for ResultGrid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResultGrid")
            .field("columns", &self.columns.len())
            .field("cached_pages", &self.cache.len())
            .field("loaded_rows", &self.loaded_rows)
            .field("done", &self.done)
            .field("truncated", &self.truncated)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use tokio::sync::mpsc;

    use super::*;
    use crate::{
        QueryActivity, QueryControl, QueryResult, RowPage, RowStream, Value,
    };

    fn row(value: i64) -> Row {
        Row::new(vec![Value::Integer(value)]).unwrap()
    }

    fn row_set(pages: Vec<(Vec<Row>, bool)>) -> RowSet {
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + Duration::from_secs(30),
            Arc::new(|| {}),
        );
        let (sender, receiver) = mpsc::channel(4);
        tokio::spawn(async move {
            for (rows, done) in pages {
                let page = RowPage::new(rows, done).unwrap();
                if sender.send(Ok(page)).await.is_err() {
                    return;
                }
            }
        });
        QueryResult::rows(
            vec![Column::new("value", None).unwrap()],
            RowStream::new(receiver, activity),
        )
        .unwrap()
        .into_rows()
        .unwrap()
    }

    #[tokio::test]
    async fn grid_loads_pages_and_evicts_old_cached_pages() {
        let pages = vec![
            (vec![row(1), row(2)], false),
            (vec![row(3), row(4)], false),
            (vec![row(5)], true),
        ];
        let mut grid = ResultGrid::with_bounds(row_set(pages), 2, MAX_GRID_ROWS).unwrap();
        assert_eq!(grid.columns()[0].name(), "value");
        assert!(grid.window(0, 1).is_err());

        let page = grid.load_next().await.unwrap().unwrap();
        assert_eq!(page.index(), 0);
        assert_eq!(page.start_row(), 0);
        assert_eq!(grid.loaded_rows(), 2);
        assert_eq!(grid.window(0, 2).unwrap().rows().len(), 2);

        assert!(grid.load_next().await.unwrap().is_some());
        assert!(grid.load_next().await.unwrap().is_some());
        assert!(grid.is_done());
        assert_eq!(grid.loaded_rows(), 5);
        assert_eq!(grid.cached_pages(), 2);
        assert!(grid.window(0, 1).is_err());

        let window = grid.window(2, 2).unwrap();
        assert_eq!(window.start_row(), 2);
        assert_eq!(window.rows().to_vec(), vec![row(3), row(4)]);
        assert!(!window.is_done());
        let window = grid.window(4, 2).unwrap();
        assert_eq!(window.rows().to_vec(), vec![row(5)]);
        assert!(window.is_done());
        assert!(grid.load_next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn grid_stops_at_its_row_bound_and_marks_truncation() {
        let pages = vec![(vec![row(1), row(2)], false), (vec![row(3), row(4)], true)];
        let mut grid = ResultGrid::with_bounds(row_set(pages), 4, 3).unwrap();
        assert!(grid.load_next().await.unwrap().is_some());
        assert!(grid.load_next().await.unwrap().is_some());
        assert!(grid.is_done());
        assert!(grid.is_truncated());
        assert_eq!(grid.loaded_rows(), 3);
        let window = grid.window(2, 5).unwrap();
        assert_eq!(window.rows().to_vec(), vec![row(3)]);
        assert!(window.is_done());
        assert!(window.is_truncated());
        assert!(grid.load_next().await.unwrap().is_none());

        let mut empty = ResultGrid::with_bounds(row_set(vec![(Vec::new(), true)]), 4, 4).unwrap();
        assert!(empty.load_next().await.unwrap().is_none());
        assert!(empty.is_done());
    }

    #[tokio::test]
    async fn grid_bounds_must_be_non_zero_and_debug_hides_rows() {
        let grid = ResultGrid::new(row_set(vec![(vec![row(1)], true)]));
        assert!(!format!("{grid:?}").contains("Integer"));
        assert_eq!(
            ResultGrid::with_bounds(row_set(vec![]), 0, 1).unwrap_err(),
            Error::InvalidInput
        );
        assert_eq!(
            ResultGrid::with_bounds(row_set(vec![]), 1, 0).unwrap_err(),
            Error::InvalidInput
        );
    }
}
