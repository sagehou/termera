// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use termera_domain::{Error, Owner};

use crate::{
    audit::{AuditCategory, AuditLog},
    bounded::BoundedList,
    clock::{Clock, SystemClock},
    platform::HostPlatform,
    sync::lock,
};

#[cfg(target_os = "linux")]
mod linux;

pub const MIN_MONITOR_INTERVAL: Duration = Duration::from_secs(1);
pub const MAX_MONITOR_INTERVAL: Duration = Duration::from_secs(3600);
pub const DEFAULT_MONITOR_INTERVAL: Duration = Duration::from_secs(5);
pub const MAX_MONITORED_OWNERS: usize = 16;
pub const MAX_PROCESSES_LIMIT: usize = 8192;
pub const MAX_PORTS_LIMIT: usize = 8192;
pub const MAX_INTERFACES_LIMIT: usize = 256;
pub const MAX_DISKS_LIMIT: usize = 128;
pub const MAX_SERVICES_LIMIT: usize = 2048;
pub const MAX_CORES_LIMIT: usize = 256;
pub const DEFAULT_MAX_PROCESSES: usize = 512;
pub const DEFAULT_MAX_PORTS: usize = 512;
pub const DEFAULT_MAX_INTERFACES: usize = 64;
pub const DEFAULT_MAX_DISKS: usize = 32;
pub const DEFAULT_MAX_SERVICES: usize = 256;
pub const DEFAULT_MAX_CORES: usize = 64;

/// Sampling policy and output limits for a host monitor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorConfig {
    interval: Duration,
    max_processes: usize,
    max_ports: usize,
    max_interfaces: usize,
    max_disks: usize,
    max_services: usize,
    max_cores: usize,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_MONITOR_INTERVAL,
            max_processes: DEFAULT_MAX_PROCESSES,
            max_ports: DEFAULT_MAX_PORTS,
            max_interfaces: DEFAULT_MAX_INTERFACES,
            max_disks: DEFAULT_MAX_DISKS,
            max_services: DEFAULT_MAX_SERVICES,
            max_cores: DEFAULT_MAX_CORES,
        }
    }
}

impl MonitorConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn interval(&self) -> Duration {
        self.interval
    }

    pub const fn max_processes(&self) -> usize {
        self.max_processes
    }

    pub const fn max_ports(&self) -> usize {
        self.max_ports
    }

    pub const fn max_interfaces(&self) -> usize {
        self.max_interfaces
    }

    pub const fn max_disks(&self) -> usize {
        self.max_disks
    }

    pub const fn max_services(&self) -> usize {
        self.max_services
    }

    pub const fn max_cores(&self) -> usize {
        self.max_cores
    }

    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    pub fn with_process_limit(mut self, limit: usize) -> Self {
        self.max_processes = limit;
        self
    }

    pub fn with_port_limit(mut self, limit: usize) -> Self {
        self.max_ports = limit;
        self
    }

    pub fn with_interface_limit(mut self, limit: usize) -> Self {
        self.max_interfaces = limit;
        self
    }

    pub fn with_disk_limit(mut self, limit: usize) -> Self {
        self.max_disks = limit;
        self
    }

    pub fn with_service_limit(mut self, limit: usize) -> Self {
        self.max_services = limit;
        self
    }

    pub fn with_core_limit(mut self, limit: usize) -> Self {
        self.max_cores = limit;
        self
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.interval < MIN_MONITOR_INTERVAL || self.interval > MAX_MONITOR_INTERVAL {
            return Err(Error::InvalidInput);
        }
        validate_limit(self.max_processes, MAX_PROCESSES_LIMIT)?;
        validate_limit(self.max_ports, MAX_PORTS_LIMIT)?;
        validate_limit(self.max_interfaces, MAX_INTERFACES_LIMIT)?;
        validate_limit(self.max_disks, MAX_DISKS_LIMIT)?;
        validate_limit(self.max_services, MAX_SERVICES_LIMIT)?;
        validate_limit(self.max_cores, MAX_CORES_LIMIT)
    }
}

fn validate_limit(value: usize, maximum: usize) -> Result<(), Error> {
    if value == 0 || value > maximum {
        Err(Error::InvalidInput)
    } else {
        Ok(())
    }
}

/// One CPU sample. Utilization is absent on the first sample.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuMetrics {
    pub overall_percent: Option<f32>,
    pub cores: Vec<Option<f32>>,
    pub core_count: usize,
    pub omitted_cores: usize,
    pub load_average: [f32; 3],
    pub uptime_seconds: Option<u64>,
}

impl Default for CpuMetrics {
    fn default() -> Self {
        Self {
            overall_percent: None,
            cores: Vec::new(),
            core_count: 0,
            omitted_cores: 0,
            load_average: [0.0; 3],
            uptime_seconds: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub usage_percent: f32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiskMetrics {
    pub filesystem: String,
    pub mount_point: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub usage_percent: u32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NetworkInterface {
    pub name: String,
    pub state: String,
    pub mtu: Option<u64>,
    pub speed_mbps: Option<u64>,
    pub received_bytes: u64,
    pub transmitted_bytes: u64,
    pub receive_errors: u64,
    pub transmit_errors: u64,
    pub receive_dropped: u64,
    pub transmit_dropped: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    pub state: String,
    pub threads: u64,
    pub resident_bytes: u64,
    pub user_id: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortProtocol {
    Tcp,
    Udp,
}

impl PortProtocol {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddressFamily {
    Ipv4,
    Ipv6,
}

impl AddressFamily {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Ipv4 => "ipv4",
            Self::Ipv6 => "ipv6",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortState {
    Listening,
    Bound,
}

impl PortState {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Bound => "bound",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortInfo {
    pub protocol: PortProtocol,
    pub family: AddressFamily,
    pub address: String,
    pub port: u16,
    pub state: PortState,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ServiceInfo {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

/// A known limitation of the emitted sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MonitorNote {
    CpuBaseline,
    DiskUsageUnavailable,
    ServiceInventoryUnavailable,
    InterfaceAddressesUnavailable,
    PortHoldersUnavailable,
    ProcessScanTruncated,
}

impl MonitorNote {
    pub const fn code(self) -> &'static str {
        match self {
            Self::CpuBaseline => "cpu_baseline",
            Self::DiskUsageUnavailable => "disk_usage_unavailable",
            Self::ServiceInventoryUnavailable => "service_inventory_unavailable",
            Self::InterfaceAddressesUnavailable => "interface_addresses_unavailable",
            Self::PortHoldersUnavailable => "port_holders_unavailable",
            Self::ProcessScanTruncated => "process_scan_truncated",
        }
    }
}

/// One bounded, owner-scoped host sample.
#[derive(Clone, Debug, PartialEq)]
pub struct HostSnapshot {
    pub owner: Owner,
    pub sequence: u64,
    pub sampled_at: SystemTime,
    pub platform: HostPlatform,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub disks: BoundedList<DiskMetrics>,
    pub interfaces: BoundedList<NetworkInterface>,
    pub processes: BoundedList<ProcessInfo>,
    pub ports: BoundedList<PortInfo>,
    pub services: BoundedList<ServiceInfo>,
    pub notes: Vec<MonitorNote>,
}

/// A sampling result. `fresh` is false when the configured interval has not elapsed.
#[derive(Clone, Debug)]
pub struct MonitorReading {
    pub snapshot: Arc<HostSnapshot>,
    pub fresh: bool,
    pub next_sample_in: Duration,
}

pub(crate) struct HostMetrics {
    pub(crate) cpu: CpuMetrics,
    pub(crate) memory: MemoryMetrics,
    pub(crate) disks: BoundedList<DiskMetrics>,
    pub(crate) interfaces: BoundedList<NetworkInterface>,
    pub(crate) processes: BoundedList<ProcessInfo>,
    pub(crate) ports: BoundedList<PortInfo>,
    pub(crate) services: BoundedList<ServiceInfo>,
    pub(crate) notes: Vec<MonitorNote>,
}

impl Default for HostMetrics {
    fn default() -> Self {
        Self {
            cpu: CpuMetrics::default(),
            memory: MemoryMetrics::default(),
            disks: BoundedList::empty(),
            interfaces: BoundedList::empty(),
            processes: BoundedList::empty(),
            ports: BoundedList::empty(),
            services: BoundedList::empty(),
            notes: Vec::new(),
        }
    }
}

pub(crate) trait HostSource: Send + Sync {
    fn platform(&self) -> HostPlatform;
    fn sample(&self, config: &MonitorConfig) -> Result<HostMetrics, Error>;
}

impl<T: HostSource + ?Sized> HostSource for Arc<T> {
    fn platform(&self) -> HostPlatform {
        (**self).platform()
    }

    fn sample(&self, config: &MonitorConfig) -> Result<HostMetrics, Error> {
        (**self).sample(config)
    }
}

struct UnsupportedSource {
    platform: HostPlatform,
}

impl HostSource for UnsupportedSource {
    fn platform(&self) -> HostPlatform {
        self.platform
    }

    fn sample(&self, _config: &MonitorConfig) -> Result<HostMetrics, Error> {
        Err(Error::Unsupported)
    }
}

#[cfg(target_os = "linux")]
fn default_source() -> Box<dyn HostSource> {
    Box::new(linux::LinuxSource::new())
}

#[cfg(not(target_os = "linux"))]
fn default_source() -> Box<dyn HostSource> {
    Box::new(UnsupportedSource {
        platform: HostPlatform::current(),
    })
}

#[derive(Default)]
struct OwnerMonitor {
    consumers: usize,
    sequence: u64,
    last: Option<Arc<HostSnapshot>>,
    last_sampled: Option<Instant>,
}

#[derive(Default)]
struct MonitorState {
    closed: bool,
    owners: BTreeMap<Owner, OwnerMonitor>,
}

struct MonitorInner {
    config: MonitorConfig,
    source: Box<dyn HostSource>,
    clock: Arc<dyn Clock>,
    audit: Arc<AuditLog>,
    sampling: Mutex<()>,
    state: Mutex<MonitorState>,
}

/// Rate-limited host monitoring with explicit consumer demand.
///
/// A caller holds a [`MonitorWatch`] while a view or service needs samples. The
/// owner entry, its cache, and its sequence are removed when the last watch for
/// that owner is dropped, so an idle monitor retains no host snapshot.
#[derive(Clone)]
pub struct Monitor {
    inner: Arc<MonitorInner>,
}

impl Monitor {
    pub fn new(config: MonitorConfig) -> Result<Self, Error> {
        config.validate()?;
        Ok(Self::with_source(
            config,
            default_source(),
            Arc::new(SystemClock),
            Arc::new(AuditLog::new()),
        ))
    }

    pub(crate) fn with_source(
        config: MonitorConfig,
        source: Box<dyn HostSource>,
        clock: Arc<dyn Clock>,
        audit: Arc<AuditLog>,
    ) -> Self {
        Self {
            inner: Arc::new(MonitorInner {
                config,
                source,
                clock,
                audit,
                sampling: Mutex::new(()),
                state: Mutex::new(MonitorState::default()),
            }),
        }
    }

    pub fn config(&self) -> &MonitorConfig {
        &self.inner.config
    }

    pub fn platform(&self) -> HostPlatform {
        self.inner.source.platform()
    }

    pub fn audit(&self) -> &AuditLog {
        &self.inner.audit
    }

    /// Registers one consumer for `owner`.
    pub fn watch(&self, owner: Owner) -> Result<MonitorWatch, Error> {
        let started = {
            let mut state = lock(&self.inner.state);
            if state.closed {
                return Err(Error::Unavailable);
            }
            if let Some(entry) = state.owners.get_mut(&owner) {
                entry.consumers = entry
                    .consumers
                    .checked_add(1)
                    .ok_or(Error::ResourceExhausted)?;
                false
            } else {
                if state.owners.len() >= MAX_MONITORED_OWNERS {
                    return Err(Error::ResourceExhausted);
                }
                state.owners.insert(
                    owner,
                    OwnerMonitor {
                        consumers: 1,
                        ..OwnerMonitor::default()
                    },
                );
                true
            }
        };
        if started {
            self.inner.audit.record(
                owner,
                AuditCategory::Monitoring,
                "monitor.started",
                "active",
                None,
            );
        }
        Ok(MonitorWatch {
            monitor: self.clone(),
            owner,
            active: true,
        })
    }

    /// The most recent snapshot for an owner, if one has been sampled.
    pub fn latest(&self, owner: Owner) -> Option<Arc<HostSnapshot>> {
        lock(&self.inner.state)
            .owners
            .get(&owner)
            .and_then(|entry| entry.last.clone())
    }

    /// The number of owners with at least one live watch.
    pub fn watched_owners(&self) -> usize {
        lock(&self.inner.state).owners.len()
    }

    /// The number of live watches across all owners.
    pub fn active_watches(&self) -> usize {
        lock(&self.inner.state)
            .owners
            .values()
            .map(|entry| entry.consumers)
            .sum()
    }

    pub fn is_idle(&self) -> bool {
        self.watched_owners() == 0
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.inner.state).closed
    }

    /// Stops sampling, clears every cached snapshot, and refuses new watches.
    pub fn shutdown(&self) {
        let owners = {
            let mut state = lock(&self.inner.state);
            state.closed = true;
            let owners: Vec<Owner> = state.owners.keys().copied().collect();
            state.owners.clear();
            owners
        };
        for owner in owners {
            self.inner.audit.record(
                owner,
                AuditCategory::Monitoring,
                "monitor.stopped",
                "shutdown",
                None,
            );
        }
    }

    fn release(&self, owner: Owner) {
        let stopped = {
            let mut state = lock(&self.inner.state);
            let remove = match state.owners.get_mut(&owner) {
                Some(entry) => {
                    entry.consumers = entry.consumers.saturating_sub(1);
                    entry.consumers == 0
                }
                None => false,
            };
            if remove {
                state.owners.remove(&owner);
            }
            remove
        };
        if stopped {
            self.inner.audit.record(
                owner,
                AuditCategory::Monitoring,
                "monitor.stopped",
                "idle",
                None,
            );
        }
    }

    fn sample(&self, owner: Owner) -> Result<MonitorReading, Error> {
        let _sampling = lock(&self.inner.sampling);
        let now = self.inner.clock.instant();
        let (cached, last_sampled) = {
            let state = lock(&self.inner.state);
            if state.closed {
                return Err(Error::Cancelled);
            }
            let entry = state.owners.get(&owner).ok_or(Error::Cancelled)?;
            (entry.last.clone(), entry.last_sampled)
        };

        let interval = self.inner.config.interval;
        let due = last_sampled.is_none_or(|last| now.saturating_duration_since(last) >= interval);
        if !due {
            let last = last_sampled.ok_or(Error::Internal)?;
            let snapshot = cached.ok_or(Error::Internal)?;
            let next_sample_in = interval.saturating_sub(now.saturating_duration_since(last));
            return Ok(MonitorReading {
                snapshot,
                fresh: false,
                next_sample_in,
            });
        }

        let metrics = match self.inner.source.sample(&self.inner.config) {
            Ok(metrics) => metrics,
            Err(error) => {
                self.inner.audit.record(
                    owner,
                    AuditCategory::Monitoring,
                    "monitor.sample",
                    error.code(),
                    None,
                );
                return Err(error);
            }
        };
        let sampled_at = self.inner.clock.system_time();
        let sampled = self.inner.clock.instant();

        let mut state = lock(&self.inner.state);
        if state.closed {
            return Err(Error::Cancelled);
        }
        let entry = state.owners.get_mut(&owner).ok_or(Error::Cancelled)?;
        entry.sequence = entry
            .sequence
            .checked_add(1)
            .ok_or(Error::ResourceExhausted)?;
        let snapshot = Arc::new(HostSnapshot {
            owner,
            sequence: entry.sequence,
            sampled_at,
            platform: self.inner.source.platform(),
            cpu: metrics.cpu,
            memory: metrics.memory,
            disks: metrics.disks,
            interfaces: metrics.interfaces,
            processes: metrics.processes,
            ports: metrics.ports,
            services: metrics.services,
            notes: metrics.notes,
        });
        entry.last = Some(snapshot.clone());
        entry.last_sampled = Some(sampled);
        Ok(MonitorReading {
            snapshot,
            fresh: true,
            next_sample_in: interval,
        })
    }
}

/// A consumer's demand for monitoring. Dropping it removes one consumer.
pub struct MonitorWatch {
    monitor: Monitor,
    owner: Owner,
    active: bool,
}

impl MonitorWatch {
    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Samples if the configured interval has elapsed, otherwise returns the cache.
    pub fn sample(&self) -> Result<MonitorReading, Error> {
        if !self.active {
            return Err(Error::Cancelled);
        }
        self.monitor.sample(self.owner)
    }

    pub fn latest(&self) -> Option<Arc<HostSnapshot>> {
        if self.active {
            self.monitor.latest(self.owner)
        } else {
            None
        }
    }

    /// Releases the watch without waiting for `Drop`.
    pub fn stop(mut self) {
        self.release();
    }

    fn release(&mut self) {
        if self.active {
            self.active = false;
            self.monitor.release(self.owner);
        }
    }
}

impl Drop for MonitorWatch {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use termera_domain::{TenantId, UserId};

    use super::*;
    use crate::clock::ManualClock;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    struct TestSource {
        calls: Arc<AtomicUsize>,
        failure: Mutex<Option<Error>>,
    }

    impl TestSource {
        fn new() -> (Arc<Self>, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Arc::new(Self {
                    calls: calls.clone(),
                    failure: Mutex::new(None),
                }),
                calls,
            )
        }

        fn failing(error: Error) -> Arc<Self> {
            Arc::new(Self {
                calls: Arc::new(AtomicUsize::new(0)),
                failure: Mutex::new(Some(error)),
            })
        }
    }

    impl HostSource for TestSource {
        fn platform(&self) -> HostPlatform {
            HostPlatform::current()
        }

        fn sample(&self, _config: &MonitorConfig) -> Result<HostMetrics, Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = *lock(&self.failure) {
                return Err(error);
            }
            Ok(HostMetrics::default())
        }
    }

    fn monitor(source: Arc<TestSource>, clock: Arc<ManualClock>) -> (Monitor, Arc<AuditLog>) {
        let audit = Arc::new(AuditLog::new());
        let monitor = Monitor::with_source(
            MonitorConfig::default(),
            Box::new(source),
            clock,
            audit.clone(),
        );
        (monitor, audit)
    }

    #[test]
    fn sampling_is_rate_limited_and_sequences_increase() {
        let (source, calls) = TestSource::new();
        let clock = Arc::new(ManualClock::new());
        let (monitor, _audit) = monitor(source, clock.clone());
        let watch = monitor.watch(owner(1)).unwrap();

        let first = watch.sample().unwrap();
        assert!(first.fresh);
        assert_eq!(first.snapshot.sequence, 1);
        assert_eq!(first.next_sample_in, DEFAULT_MONITOR_INTERVAL);

        let second = watch.sample().unwrap();
        assert!(!second.fresh);
        assert_eq!(second.snapshot.sequence, 1);
        assert_eq!(second.next_sample_in, DEFAULT_MONITOR_INTERVAL);

        clock.advance(DEFAULT_MONITOR_INTERVAL);
        let third = watch.sample().unwrap();
        assert!(third.fresh);
        assert_eq!(third.snapshot.sequence, 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_last_consumer_stops_sampling_and_clears_the_cache() {
        let (source, calls) = TestSource::new();
        let clock = Arc::new(ManualClock::new());
        let (monitor, audit) = monitor(source, clock);

        let watch = monitor.watch(owner(1)).unwrap();
        assert_eq!(monitor.watched_owners(), 1);
        assert_eq!(monitor.active_watches(), 1);
        watch.sample().unwrap();
        assert!(monitor.latest(owner(1)).is_some());
        drop(watch);
        assert!(monitor.is_idle());
        assert_eq!(monitor.active_watches(), 0);
        assert!(monitor.latest(owner(1)).is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let watch = monitor.watch(owner(1)).unwrap();
        let reading = watch.sample().unwrap();
        assert!(reading.fresh);
        assert_eq!(reading.snapshot.sequence, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let entries = audit.entries(owner(1), 0);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].action(), "monitor.started");
        assert_eq!(entries[1].action(), "monitor.stopped");
        assert_eq!(entries[2].action(), "monitor.started");
    }

    #[test]
    fn owners_are_isolated_and_shutdown_refuses_work() {
        let (source, _calls) = TestSource::new();
        let clock = Arc::new(ManualClock::new());
        let (monitor, _audit) = monitor(source, clock);
        let first = monitor.watch(owner(1)).unwrap();
        let second = monitor.watch(owner(2)).unwrap();
        assert_eq!(first.sample().unwrap().snapshot.sequence, 1);
        assert_eq!(second.sample().unwrap().snapshot.sequence, 1);
        assert_eq!(first.sample().unwrap().snapshot.owner, owner(1));
        assert_eq!(second.sample().unwrap().snapshot.owner, owner(2));

        monitor.shutdown();
        assert!(monitor.is_closed());
        assert!(monitor.is_idle());
        assert!(matches!(first.sample(), Err(Error::Cancelled)));
        assert!(matches!(second.sample(), Err(Error::Cancelled)));
        assert!(matches!(monitor.watch(owner(3)), Err(Error::Unavailable)));
    }

    #[test]
    fn watch_capacity_is_bounded() {
        let (source, _calls) = TestSource::new();
        let clock = Arc::new(ManualClock::new());
        let (monitor, _audit) = monitor(source, clock);
        let mut watches = Vec::new();
        for index in 0..MAX_MONITORED_OWNERS {
            watches.push(monitor.watch(owner(index as u128 + 1)).unwrap());
        }
        assert!(matches!(
            monitor.watch(owner(MAX_MONITORED_OWNERS as u128 + 1)),
            Err(Error::ResourceExhausted)
        ));
        drop(watches.pop());
        assert!(
            monitor
                .watch(owner(MAX_MONITORED_OWNERS as u128 + 1))
                .is_ok()
        );
    }

    #[test]
    fn config_rejects_out_of_range_limits() {
        assert_eq!(
            MonitorConfig::default()
                .with_interval(Duration::from_millis(999))
                .validate(),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            MonitorConfig::default()
                .with_interval(Duration::from_secs(3601))
                .validate(),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            MonitorConfig::default().with_process_limit(0).validate(),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            MonitorConfig::default()
                .with_port_limit(MAX_PORTS_LIMIT + 1)
                .validate(),
            Err(Error::InvalidInput)
        );
        assert_eq!(MonitorConfig::default().validate(), Ok(()));
    }

    #[test]
    fn sample_failures_are_audited() {
        let clock = Arc::new(ManualClock::new());
        let (monitor, audit) = monitor(TestSource::failing(Error::Unavailable), clock);
        let watch = monitor.watch(owner(1)).unwrap();
        assert!(matches!(watch.sample(), Err(Error::Unavailable)));
        let entries = audit.entries(owner(1), 0);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].action(), "monitor.sample");
        assert_eq!(entries[1].outcome(), "unavailable");
    }

    #[test]
    fn explicit_stop_releases_the_same_way_as_drop() {
        let (source, _calls) = TestSource::new();
        let clock = Arc::new(ManualClock::new());
        let (monitor, _audit) = monitor(source, clock);
        let watch = monitor.watch(owner(1)).unwrap();
        watch.stop();
        assert!(monitor.is_idle());
    }
}
