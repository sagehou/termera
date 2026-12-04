// SPDX-License-Identifier: GPL-3.0-only

//! Large-directory acceptance for P15 / [#13](https://github.com/sagehou/termera/issues/13).
//!
//! The P03 benchmark procedure fixes the large-data workload at 100,000 synthetic
//! rows and the browsing pattern at ten pages followed by the end
//! ([benchmark procedure](../../../docs/evidence/m0/benchmarks/README.md)). This
//! suite applies that workload to the local file provider and checks the parts of
//! "the UI remains responsive for large directories" that the provider owns:
//!
//! * the Files pane becomes usable after one page instead of enumerating the whole
//!   directory (`read_pane` opens the directory and reads one 128-entry page),
//! * every page is bounded and every entry is delivered exactly once with an
//!   accurate `has_more`,
//! * a 100 ms heartbeat on the same runtime keeps running while pages are fetched,
//!   so filesystem enumeration does not execute on the event-loop worker, and
//! * the measurement itself is credible: three trials are reported with a median,
//!   and a negative control proves the heartbeat detects a blocked event loop.
//!
//! No absolute latency target is asserted here. The repository has not frozen a
//! large-directory budget: `docs/QUALITY.md` defers performance targets to P22,
//! and the issue states only that the UI must remain responsive. The gates below
//! therefore come from existing product contracts (a 128-entry page and the 20 s
//! browse deadline used by the native Files pane) plus one instrumentation bound:
//! a 1 s event-loop gap. That bound is a regression detector for work running on
//! the event-loop thread, not a performance target. Observed values are printed
//! as `LARGE_DIRECTORY` lines for the benchmark record.

#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

use std::{
    collections::HashSet,
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::{
    Owner, RequestContext, TenantId, UserId,
    files::{FileKind, FilePath, FileProvider},
};
use termera_files::LocalFiles;
use tokio::{runtime::Handle, task::JoinHandle};

const ENTRIES: usize = 100_000;
const PAGE_ENTRIES: usize = 128;
const SCROLL_PAGES: usize = 10;
const TRIALS: usize = 3;
/// Matches `BROWSE_TIMEOUT` in `crates/termera-native/src/files_view.rs`.
const BROWSE_DEADLINE: Duration = Duration::from_secs(20);
const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(10);
/// Instrumentation bound: filesystem work must not occupy the event loop for a
/// full second. This is far below the browse deadline and far above scheduler
/// jitter, so it detects accidental inline enumeration without gating latency.
const EVENT_LOOP_GAP_LIMIT: Duration = Duration::from_secs(1);
const FIXTURE_PREFIX: &str = "entry";

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn request() -> RequestContext<'static> {
    RequestContext::new(owner(), Instant::now() + BROWSE_DEADLINE, &|| false)
}

fn fixture_names() -> Vec<String> {
    (0..ENTRIES)
        .map(|index| format!("{FIXTURE_PREFIX}-{index:06}"))
        .collect()
}

fn create_fixture(root: &Path, names: &[String]) -> Duration {
    let started = Instant::now();
    for name in names {
        fs::File::create(root.join(name)).expect("create fixture entry");
    }
    started.elapsed()
}

fn count_entries(root: &Path) -> usize {
    fs::read_dir(root).expect("read fixture").count()
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

/// Nearest-rank percentile of a sample set.
fn percentile(samples: &[Duration], percent: usize) -> Duration {
    assert!(!samples.is_empty(), "percentile needs a sample");
    assert!(percent > 0 && percent <= 100, "percentile is a percentage");
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted[rank - 1]
}

struct Heartbeat {
    stop: Arc<AtomicBool>,
    ticks: Arc<Mutex<Vec<Instant>>>,
    task: JoinHandle<()>,
    start: Instant,
}

impl Heartbeat {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ticks = Arc::new(Mutex::new(Vec::new()));
        let worker_stop = stop.clone();
        let worker_ticks = ticks.clone();
        let start = Instant::now();
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if worker_stop.load(Ordering::Relaxed) {
                    break;
                }
                worker_ticks
                    .lock()
                    .expect("heartbeat lock")
                    .push(Instant::now());
            }
        });
        Self {
            stop,
            ticks,
            task,
            start,
        }
    }

    /// Stop the heartbeat and return the gaps between consecutive ticks,
    /// including the boundaries of the measured phase.
    async fn finish(self) -> Vec<Duration> {
        self.stop.store(true, Ordering::Relaxed);
        self.task.await.expect("heartbeat task");
        let end = Instant::now();
        let ticks = self.ticks.lock().expect("heartbeat lock");
        let mut bounds = Vec::with_capacity(ticks.len() + 2);
        bounds.push(self.start);
        bounds.extend(ticks.iter().copied());
        bounds.push(end);
        bounds.windows(2).map(|pair| pair[1] - pair[0]).collect()
    }
}

fn gap_report(gaps: &[Duration]) -> (Duration, Duration, Duration) {
    (
        percentile(gaps, 50),
        percentile(gaps, 95),
        gaps.iter().copied().max().expect("heartbeat gaps"),
    )
}

#[tokio::test]
#[ignore = "large-directory acceptance runs in the Files large directory workflow"]
async fn a_large_directory_pages_in_bounded_responsive_batches() {
    let fixture = tempfile::tempdir().expect("fixture directory");
    let expected = fixture_names();
    let create_time = create_fixture(fixture.path(), &expected);
    assert_eq!(expected.len(), ENTRIES);
    println!(
        "LARGE_DIRECTORY_FIXTURE entries={ENTRIES} create_ms={:.3}",
        millis(create_time)
    );

    let root = FilePath::default();
    let mut first_pages = Vec::with_capacity(TRIALS);
    let mut full_listings = Vec::with_capacity(TRIALS);

    for trial in 1..=TRIALS {
        let provider = LocalFiles::open(fixture.path(), owner(), Handle::current())
            .expect("open local provider");
        let heartbeat = Heartbeat::start();
        let started = Instant::now();

        // This is the work `read_pane` performs before the Files pane becomes usable.
        let mut reader = provider
            .open_directory(request(), &root)
            .await
            .expect("open directory");
        let first = reader.next_page(request()).await.expect("first page");
        let first_page = started.elapsed();
        assert_eq!(
            first.entries.len(),
            PAGE_ENTRIES,
            "the first page shows one bounded batch"
        );
        assert!(
            first.has_more,
            "the pane is usable before the remaining entries are read"
        );

        let mut observed = HashSet::with_capacity(ENTRIES);
        let mut pages = 1;
        let mut entries = 0;
        let mut has_more = first.has_more;
        for entry in first.entries {
            assert_eq!((entry.kind, entry.size), (FileKind::File, Some(0)));
            assert!(observed.insert(entry.name.as_os_str().to_owned()));
            entries += 1;
        }

        for _ in 0..SCROLL_PAGES {
            let page = reader.next_page(request()).await.expect("scrolled page");
            pages += 1;
            assert!(
                page.entries.len() <= PAGE_ENTRIES,
                "a page is at most {PAGE_ENTRIES} entries"
            );
            has_more = page.has_more;
            for entry in page.entries {
                assert!(observed.insert(entry.name.as_os_str().to_owned()));
                entries += 1;
            }
        }
        let ten_pages = started.elapsed();
        let scrolled_entries = entries;

        // "Jump to the end": page until the provider reports the directory exhausted.
        while has_more {
            let page = reader.next_page(request()).await.expect("remaining page");
            pages += 1;
            assert!(
                page.entries.len() <= PAGE_ENTRIES,
                "a page is at most {PAGE_ENTRIES} entries"
            );
            has_more = page.has_more;
            for entry in page.entries {
                assert!(observed.insert(entry.name.as_os_str().to_owned()));
                entries += 1;
            }
        }
        let full_listing = started.elapsed();
        let gaps = heartbeat.finish().await;

        assert_eq!(entries, ENTRIES, "every entry is delivered exactly once");
        assert_eq!(
            pages,
            ENTRIES.div_ceil(PAGE_ENTRIES),
            "bounded pages cover the directory"
        );
        assert_eq!(observed.len(), ENTRIES);
        assert!(
            expected
                .iter()
                .all(|name| observed.contains(std::ffi::OsStr::new(name))),
            "the delivered names match the fixture"
        );
        assert!(
            first_page < BROWSE_DEADLINE,
            "first usable page stays inside the browse deadline"
        );

        let (p50, p95, max) = gap_report(&gaps);
        assert!(
            !gaps.is_empty() && max < EVENT_LOOP_GAP_LIMIT,
            "trial {trial}: the event loop stalled for {max:?} while paging; \
             filesystem work must stay on the blocking pool"
        );

        println!(
            "LARGE_DIRECTORY {{\"trial\":{trial},\"entries\":{ENTRIES},\
             \"pages\":{pages},\"page_entries\":{PAGE_ENTRIES},\
             \"scrolled_entries\":{scrolled_entries},\
             \"first_page_ms\":{:.3},\"ten_pages_ms\":{:.3},\
             \"full_listing_ms\":{:.3},\"heartbeat_ticks\":{},\
             \"heartbeat_p50_ms\":{:.3},\"heartbeat_p95_ms\":{:.3},\
             \"heartbeat_max_ms\":{:.3}}}",
            millis(first_page),
            millis(ten_pages),
            millis(full_listing),
            gaps.len().saturating_sub(1),
            millis(p50),
            millis(p95),
            millis(max),
        );

        first_pages.push(first_page);
        full_listings.push(full_listing);
    }

    assert_eq!(
        count_entries(fixture.path()),
        ENTRIES,
        "the fixture still holds exactly the expected entries"
    );
    println!(
        "LARGE_DIRECTORY_MEDIAN first_page_ms={:.3} full_listing_ms={:.3}",
        millis(percentile(&first_pages, 50)),
        millis(percentile(&full_listings, 50)),
    );
    println!(
        "LARGE_DIRECTORY_RESULT PASS entries={ENTRIES} trials={TRIALS} \
         browse_deadline_ms={} event_loop_gap_limit_ms={}",
        BROWSE_DEADLINE.as_millis(),
        EVENT_LOOP_GAP_LIMIT.as_millis(),
    );
}

/// Negative control: the heartbeat must report a phase that blocked the runtime,
/// otherwise a passing heartbeat measurement would not prove anything.
#[test]
fn the_heartbeat_reports_a_blocked_event_loop() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let heartbeat = Heartbeat::start();
        tokio::time::sleep(Duration::from_millis(25)).await;
        let blocked = Instant::now();
        std::thread::sleep(Duration::from_millis(150));
        let stall = blocked.elapsed();
        tokio::time::sleep(Duration::from_millis(25)).await;
        let gaps = heartbeat.finish().await;
        let (_, _, max) = gap_report(&gaps);
        println!(
            "HEARTBEAT_CONTROL stall_ms={:.3} reported_max_ms={:.3}",
            millis(stall),
            millis(max),
        );
        assert!(
            max >= Duration::from_millis(100),
            "a 150 ms blocked phase must be visible, reported {max:?}"
        );
    });
}

#[test]
fn percentile_reports_the_observed_rank() {
    let samples = (1..=100).map(Duration::from_millis).collect::<Vec<_>>();
    assert_eq!(percentile(&samples, 50), Duration::from_millis(50));
    assert_eq!(percentile(&samples, 95), Duration::from_millis(95));
    assert_eq!(percentile(&samples, 100), Duration::from_millis(100));
    assert_eq!(percentile(&samples[..1], 50), Duration::from_millis(1));
}
