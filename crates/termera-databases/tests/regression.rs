// SPDX-License-Identifier: GPL-3.0-only

//! P22 large result-grid regression over a bounded row stream.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_databases::{
    Column, MAX_BATCH_ROWS, MAX_GRID_CACHED_PAGES, MAX_GRID_ROWS, QueryActivity, QueryControl,
    ResultGrid, Row, RowPage, RowSet, RowStream, Value,
};
use termera_domain::Error;
use tokio::sync::mpsc;

const TOTAL_ROWS: u64 = 100_000;
const WAIT: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hundred_thousand_row_grid_stays_bounded_and_stops_at_its_limit() {
    let (sender, receiver) = mpsc::channel(2);
    tokio::spawn(async move {
        let mut produced = 0_u64;
        while produced < TOTAL_ROWS {
            let count = (TOTAL_ROWS - produced).min(MAX_BATCH_ROWS as u64) as usize;
            let rows = (0..count)
                .map(|offset| {
                    let id = produced + offset as u64;
                    Row::new(vec![
                        Value::Integer(id as i64),
                        Value::Text(format!("row-{id:06}")),
                    ])
                    .unwrap()
                })
                .collect::<Vec<_>>();
            produced += count as u64;
            let done = produced == TOTAL_ROWS;
            if sender
                .send(Ok(RowPage::new(rows, done).unwrap()))
                .await
                .is_err()
            {
                return;
            }
        }
    });

    let activity = QueryActivity::new(QueryControl::new(), Instant::now() + WAIT, Arc::new(|| {}));
    let columns = vec![
        Column::new("id", None).unwrap(),
        Column::new("name", Some("TEXT".into())).unwrap(),
    ];
    let rows = RowSet::new(columns, RowStream::new(receiver, activity)).unwrap();
    let mut grid = ResultGrid::new(rows);

    loop {
        if grid.load_next().await.unwrap().is_none() {
            break;
        }
        assert!(grid.cached_pages() <= MAX_GRID_CACHED_PAGES);
        assert!(grid.loaded_rows() <= MAX_GRID_ROWS);
    }

    assert_eq!(grid.loaded_rows(), MAX_GRID_ROWS);
    assert_eq!(grid.cached_pages(), MAX_GRID_CACHED_PAGES);
    assert!(grid.is_done());
    assert!(grid.is_truncated());
    assert_eq!(grid.window(0, 1), Err(Error::NotFound));

    let window = grid.window(MAX_GRID_ROWS - 1, 1).unwrap();
    let expected = Value::Integer((MAX_GRID_ROWS - 1) as i64);
    assert_eq!(window.rows()[0].get(0), Some(&expected));
    assert!(window.is_done());
    assert!(grid.load_next().await.unwrap().is_none());
}
