// SPDX-License-Identifier: GPL-3.0-only

//! Display a local, explicitly requested watch. No SSH or external commands.
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use slint::ComponentHandle;
use termera_ops::{BoundedList, HostSnapshot, Monitor, MonitorConfig, NetworkInterface};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Error, Gui, Owner, ShellWindow, model};

const POINTS: usize = 60;
const INTERVAL: Duration = Duration::from_secs(2);

fn rates(
    previous: &BoundedList<NetworkInterface>,
    current: &BoundedList<NetworkInterface>,
    elapsed: Duration,
) -> Option<[f64; 2]> {
    if elapsed.is_zero()
        || previous.is_truncated()
        || current.is_truncated()
        || current.is_empty()
        || current.len() != previous.len()
    {
        return None;
    }
    let mut rx = 0u64;
    let mut tx = 0u64;
    for nic in current.items() {
        let last = previous.items().iter().find(|old| old.name == nic.name)?;
        rx = rx.checked_add(nic.received_bytes.checked_sub(last.received_bytes)?)?;
        tx = tx.checked_add(nic.transmitted_bytes.checked_sub(last.transmitted_bytes)?)?;
    }
    Some([rx, tx].map(|bytes| bytes as f64 / elapsed.as_secs_f64()))
}

#[derive(Clone, Copy, Default)]
struct Point {
    cpu: Option<f32>,
    memory: f32,
    network: Option<[f64; 2]>,
}

#[derive(Default)]
struct History {
    previous: Option<(Instant, Arc<HostSnapshot>)>,
    points: VecDeque<Point>,
}

impl History {
    fn push(&mut self, point: Point) {
        if self.points.len() == POINTS {
            self.points.pop_front();
        }
        self.points.push_back(point);
    }

    fn render(&mut self, window: &ShellWindow, now: Instant, snapshot: Arc<HostSnapshot>) {
        let network = self.previous.as_ref().and_then(|(at, old)| {
            rates(
                &old.interfaces,
                &snapshot.interfaces,
                now.saturating_duration_since(*at),
            )
        });
        let cpu = snapshot.cpu.overall_percent;
        let memory = &snapshot.memory;
        self.push(Point {
            cpu,
            memory: memory.usage_percent,
            network,
        });
        let gib = |bytes: u64| bytes as f64 / 1_073_741_824.;
        window.set_cpu_value(cpu.map_or_else(|| "—".into(), |v| format!("{v:.1}%").into()));
        window.set_memory_value(
            format!(
                "{:.1} / {:.1} GiB",
                gib(memory.used_bytes),
                gib(memory.total_bytes)
            )
            .into(),
        );
        window.set_network_value(network.map_or_else(
            || "—".into(),
            |[rx, tx]| format!("↓ {:.1}  ↑ {:.1} KiB/s", rx / 1024., tx / 1024.).into(),
        ));
        window.set_cpu_trace(model(
            self.points.iter().map(|p| p.cpu.unwrap_or(-1.) / 100.),
        ));
        window.set_memory_trace(model(self.points.iter().map(|p| p.memory / 100.)));
        let total = |point: &Point| point.network.map(|[rx, tx]| rx + tx);
        let peak = self.points.iter().filter_map(total).fold(1., f64::max);
        window.set_network_trace(model(
            self.points
                .iter()
                .map(|p| total(p).map_or(-1., |n| (n / peak) as f32)),
        ));
        self.previous = Some((now, snapshot));
    }
}

type Update = Result<(Instant, Arc<HostSnapshot>), Error>;

async fn collect(
    owner: Owner,
    sender: watch::Sender<Option<Update>>,
    stop: CancellationToken,
) -> Result<(), Error> {
    let monitor = Monitor::new(MonitorConfig::new().with_interval(INTERVAL))?;
    let watch = Arc::new(monitor.watch(owner)?);
    loop {
        let source = watch.clone();
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = sender.closed() => break,
            result = tokio::task::spawn_blocking(move || source.sample()) => result.map_err(|_| Error::Internal)??,
        };
        let delay = result.next_sample_in;
        if result.fresh
            && sender
                .send(Some(Ok((Instant::now(), result.snapshot))))
                .is_err()
        {
            break;
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = sender.closed() => break,
            _ = tokio::time::sleep(delay) => {}
        }
    }
    monitor.shutdown();
    Ok(())
}

pub(super) fn bind(window: &ShellWindow, state: &Gui) {
    let shell = state.borrow();
    let runtime = shell.terminals.runtime().clone();
    let owner = shell.owner;
    let weak = window.as_weak();
    let active = RefCell::new(None);
    window.set_monitor_supported(true);
    window.on_monitor_change(move |enabled| {
        // Dropping this guard cancels the old watch before accepting new data.
        active.borrow_mut().take();
        let Some(window) = weak.upgrade() else { return };
        window.set_cpu_value("—".into());
        window.set_memory_value("—".into());
        window.set_network_value("—".into());
        window.set_cpu_trace(Default::default());
        window.set_memory_trace(Default::default());
        window.set_network_trace(Default::default());
        window.set_monitor_error(0);
        window.set_monitor_open(enabled && window.get_page() == 2);
        if !window.get_monitor_open() {
            return;
        }
        let stop = CancellationToken::new();
        active.replace(Some(stop.clone().drop_guard()));
        let (tx, mut rx) = watch::channel(None);
        let worker = stop.clone();
        runtime.spawn(async move {
            if let Err(error) = collect(owner, tx.clone(), worker).await {
                let _ = tx.send(Some(Err(error)));
            }
        });
        let weak = weak.clone();
        if slint::spawn_local(async move {
            let mut history = History::default();
            while rx.changed().await.is_ok() {
                let Some(window) = weak.upgrade() else { break };
                if stop.is_cancelled() || window.get_page() != 2 {
                    break;
                }
                match rx.borrow_and_update().clone() {
                    Some(Ok((now, snapshot))) => history.render(&window, now, snapshot),
                    Some(Err(error)) => {
                        window.set_monitor_error(if error == Error::PermissionDenied {
                            1
                        } else {
                            2
                        });
                        break;
                    }
                    None => {}
                }
            }
        })
        .is_err()
        {
            active.borrow_mut().take();
            window.set_monitor_error(2);
        }
    });
}

pub(super) async fn smoke(window: &ShellWindow) -> Result<(), Box<dyn std::error::Error>> {
    let before = window.get_page();
    window.set_page(2);
    window.invoke_monitor_change(true);
    wait_for_readings(window).await?;
    window.set_page(if before == 2 { 0 } else { before });
    let (tx, rx) = tokio::sync::oneshot::channel();
    slint::Timer::single_shot(Duration::from_millis(100), move || {
        let _ = tx.send(());
    });
    rx.await?;
    assert!(!window.get_monitor_open());
    assert_eq!(window.get_memory_value(), "—");
    window.set_page(before);
    Ok(())
}

pub(super) async fn wait_for_readings(
    window: &ShellWindow,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while window.get_cpu_value() == "—" {
        if window.get_monitor_error() != 0 || Instant::now() >= deadline {
            return Err("local monitor did not receive two samples".into());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        slint::Timer::single_shot(Duration::from_millis(100), move || {
            let _ = tx.send(());
        });
        rx.await?;
    }
    assert!(window.get_cpu_value().ends_with('%'));
    assert!(window.get_memory_value().ends_with("GiB"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_resets_and_interface_changes_never_create_spikes() {
        let sample = |name: &str, bytes, omitted| {
            BoundedList::new(
                vec![NetworkInterface {
                    name: name.into(),
                    received_bytes: bytes,
                    transmitted_bytes: bytes * 2,
                    ..Default::default()
                }],
                omitted,
            )
        };
        let first = sample("a", 100, 0);
        assert_eq!(
            rates(&first, &sample("a", 150, 0), INTERVAL),
            Some([25., 50.])
        );
        for changed in [sample("b", 150, 0), sample("a", 90, 0), sample("a", 150, 1)] {
            assert_eq!(rates(&first, &changed, INTERVAL), None);
        }
        assert_eq!(rates(&first, &first, Duration::ZERO), None);
    }

    #[test]
    fn retains_only_the_last_two_minutes() {
        let mut history = History::default();
        for i in 0..=POINTS {
            history.push(Point {
                memory: i as f32,
                ..Default::default()
            });
        }
        assert_eq!(history.points.len(), POINTS);
        assert_eq!(history.points[0].memory, 1.);
    }
}
