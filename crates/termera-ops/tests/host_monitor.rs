// SPDX-License-Identifier: GPL-3.0-only

//! Host monitoring demand, rate limiting, and platform gating.

use std::time::Duration;

use termera_domain::{Error, Owner, TenantId, UserId};
use termera_ops::{HostPlatform, Monitor, MonitorConfig, MonitorNote};

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

#[test]
fn an_idle_monitor_retains_no_demand() {
    let config = MonitorConfig::default();
    let monitor = Monitor::new(config).unwrap();
    assert_eq!(monitor.platform(), HostPlatform::current());
    assert!(monitor.is_idle());
    let watch = monitor.watch(owner(1)).unwrap();
    assert_eq!(monitor.watched_owners(), 1);
    assert_eq!(monitor.active_watches(), 1);
    watch.stop();
    assert!(monitor.is_idle());
    assert_eq!(monitor.active_watches(), 0);
}

#[test]
fn invalid_configs_are_rejected() {
    assert_eq!(
        Monitor::new(MonitorConfig::default().with_interval(Duration::ZERO)).map(|_| ()),
        Err(Error::InvalidInput)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_samples_are_bounded_and_rate_limited() {
    let config = MonitorConfig::default()
        .with_interval(Duration::from_secs(1))
        .with_process_limit(16)
        .with_port_limit(16);
    let monitor = Monitor::new(config).unwrap();
    let watch = monitor.watch(owner(1)).unwrap();
    let first = watch.sample().unwrap();
    assert!(first.fresh);
    assert_eq!(first.snapshot.owner, owner(1));
    assert!(first.snapshot.memory.total_bytes > 0);
    assert!(!first.snapshot.processes.is_empty());
    assert!(first.snapshot.processes.len() <= 16);
    assert!(first.snapshot.ports.len() <= 16);
    assert!(
        first
            .snapshot
            .notes
            .contains(&MonitorNote::PortHoldersUnavailable)
    );
    assert!(
        first
            .snapshot
            .notes
            .contains(&MonitorNote::InterfaceAddressesUnavailable)
    );

    let second = watch.sample().unwrap();
    assert!(!second.fresh);
    assert_eq!(second.snapshot.sequence, 1);

    let entries = monitor.audit().entries(owner(1), 0);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].action(), "monitor.started");
}

#[cfg(windows)]
#[test]
fn windows_reads_only_on_demand_and_releases_the_last_watch() {
    let monitor = Monitor::new(
        MonitorConfig::new()
            .with_interface_limit(2)
            .with_interval(Duration::from_secs(1)),
    )
    .unwrap();
    assert!(monitor.platform().supports_host_metrics());
    let watch = monitor.watch(owner(1)).unwrap();
    let initial = watch.sample().unwrap();
    assert!(initial.snapshot.notes.contains(&MonitorNote::SummaryOnly));
    assert!(initial.snapshot.cpu.overall_percent.is_none());
    assert!(initial.snapshot.memory.total_bytes > 0);
    assert!(initial.snapshot.interfaces.len() <= 2);
    assert!(!watch.sample().unwrap().fresh);
    std::thread::sleep(Duration::from_millis(1050));
    let next = watch.sample().unwrap();
    assert!(next.fresh);
    assert!((0.0..=100.0).contains(&next.snapshot.cpu.overall_percent.unwrap()));
    assert_eq!(
        next.snapshot.memory.total_bytes,
        next.snapshot.memory.used_bytes + next.snapshot.memory.available_bytes
    );
    assert!(monitor.latest(owner(2)).is_none());
    drop(watch);
    assert!(monitor.is_idle() && monitor.latest(owner(1)).is_none());
}

#[cfg(not(any(target_os = "linux", windows)))]
#[test]
fn unsupported_platforms_report_unsupported() {
    let monitor = Monitor::new(MonitorConfig::default()).unwrap();
    assert!(!monitor.platform().supports_host_metrics());
    let watch = monitor.watch(owner(1)).unwrap();
    assert!(matches!(watch.sample(), Err(Error::Unsupported)));
    let entries = monitor.audit().entries(owner(1), 0);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].action(), "monitor.sample");
    assert_eq!(entries[1].outcome(), "unsupported");
}
