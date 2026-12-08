// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::BTreeMap,
    fs,
    net::{Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use termera_domain::Error;

use super::{
    AddressFamily, BoundedList, CpuMetrics, DiskMetrics, HostMetrics, HostPlatform, HostSource,
    MemoryMetrics, MonitorConfig, MonitorNote, NetworkInterface, PortInfo, PortProtocol, PortState,
    ProcessInfo, ServiceInfo,
};
use crate::{
    bounded::bounded_text,
    command::{CommandRunner, SystemRunner},
    sync::lock,
};

const MAX_PROCESS_SCAN: usize = 65_536;
const ASSUMED_PAGE_BYTES: u64 = 4096;
const MAX_TEXT_BYTES: usize = 256;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CpuTimes {
    total: u64,
    idle: u64,
}

#[derive(Default)]
struct CpuTracker {
    previous: Option<CpuTimes>,
    per_core: Vec<CpuTimes>,
}

pub(crate) struct LinuxSource {
    proc_root: PathBuf,
    sys_root: PathBuf,
    runner: Arc<dyn CommandRunner>,
    cpu: Mutex<CpuTracker>,
}

impl LinuxSource {
    pub(crate) fn new() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            sys_root: PathBuf::from("/sys"),
            runner: Arc::new(SystemRunner) as Arc<dyn CommandRunner>,
            cpu: Mutex::new(CpuTracker::default()),
        }
    }

    fn cpu_metrics(
        &self,
        config: &MonitorConfig,
        notes: &mut Vec<MonitorNote>,
    ) -> Result<CpuMetrics, Error> {
        let text = read_required(&self.proc_root.join("stat"))?;
        let (aggregate, per_core) = parse_proc_stat(&text).ok_or(Error::Unavailable)?;
        let mut tracker = lock(&self.cpu);
        let overall_percent = utilization(tracker.previous, aggregate);
        if tracker.previous.is_none() {
            notes.push(MonitorNote::CpuBaseline);
        }
        let mut cores = Vec::with_capacity(per_core.len().min(config.max_cores()));
        for (index, times) in per_core.iter().take(config.max_cores()).enumerate() {
            cores.push(utilization(tracker.per_core.get(index).copied(), *times));
        }
        let core_count = per_core.len();
        let omitted_cores = core_count.saturating_sub(cores.len());
        tracker.previous = Some(aggregate);
        tracker.per_core = per_core.into_iter().take(config.max_cores()).collect();
        drop(tracker);

        let load_average = read_optional_text(&self.proc_root.join("loadavg"))
            .and_then(|text| parse_load_average(&text))
            .unwrap_or([0.0; 3]);
        let uptime_seconds =
            read_optional_text(&self.proc_root.join("uptime")).and_then(|text| parse_uptime(&text));

        Ok(CpuMetrics {
            overall_percent,
            cores,
            core_count,
            omitted_cores,
            load_average,
            uptime_seconds,
        })
    }

    fn memory_metrics(&self) -> Result<MemoryMetrics, Error> {
        let text = read_required(&self.proc_root.join("meminfo"))?;
        let values = parse_meminfo(&text);
        let total = *values.get("MemTotal").ok_or(Error::Unavailable)?;
        let available = values
            .get("MemAvailable")
            .copied()
            .unwrap_or_else(|| {
                values.get("MemFree").copied().unwrap_or(0)
                    + values.get("Buffers").copied().unwrap_or(0)
                    + values.get("Cached").copied().unwrap_or(0)
            })
            .min(total);
        let swap_total = values.get("SwapTotal").copied().unwrap_or(0);
        let swap_free = values.get("SwapFree").copied().unwrap_or(0).min(swap_total);
        let used = total.saturating_sub(available);

        Ok(MemoryMetrics {
            total_bytes: total,
            available_bytes: available,
            used_bytes: used,
            swap_total_bytes: swap_total,
            swap_free_bytes: swap_free,
            usage_percent: percentage(used, total),
        })
    }

    fn disks(
        &self,
        config: &MonitorConfig,
        notes: &mut Vec<MonitorNote>,
    ) -> BoundedList<DiskMetrics> {
        let never = || false;
        let output = match self
            .runner
            .run("df", &["-P", "-k"], COMMAND_TIMEOUT, &never)
        {
            Ok(output) if output.succeeded() => output,
            _ => {
                notes.push(MonitorNote::DiskUsageUnavailable);
                return BoundedList::empty();
            }
        };
        let mut items = parse_df(&output.stdout);
        let omitted = items.len().saturating_sub(config.max_disks());
        items.truncate(config.max_disks());
        BoundedList::new(items, omitted)
    }

    fn interfaces(&self, config: &MonitorConfig) -> BoundedList<NetworkInterface> {
        let text = match fs::read_to_string(self.proc_root.join("net/dev")) {
            Ok(text) => text,
            Err(_) => return BoundedList::empty(),
        };
        let mut items = parse_net_dev(&text);
        for item in &mut items {
            let base = self.sys_root.join("class/net").join(&item.name);
            if let Some(state) = read_optional_text(&base.join("operstate")) {
                item.state = state;
            }
            item.mtu =
                read_optional_text(&base.join("mtu")).and_then(|value| value.parse::<u64>().ok());
            item.speed_mbps = read_optional_text(&base.join("speed"))
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value > 0)
                .map(|value| value as u64);
        }
        items.sort_by(|left, right| left.name.cmp(&right.name));
        let omitted = items.len().saturating_sub(config.max_interfaces());
        items.truncate(config.max_interfaces());
        BoundedList::new(items, omitted)
    }

    fn processes(
        &self,
        config: &MonitorConfig,
        notes: &mut Vec<MonitorNote>,
    ) -> BoundedList<ProcessInfo> {
        let directory = match fs::read_dir(&self.proc_root) {
            Ok(directory) => directory,
            Err(_) => return BoundedList::empty(),
        };
        let mut items = Vec::new();
        let mut scanned = 0usize;
        for entry in directory.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Ok(pid) = name.parse::<u32>() else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            scanned += 1;
            if scanned > MAX_PROCESS_SCAN {
                notes.push(MonitorNote::ProcessScanTruncated);
                break;
            }
            if let Some(info) = self.process_info(pid) {
                items.push(info);
            }
        }
        items.sort_by(|left, right| {
            right
                .resident_bytes
                .cmp(&left.resident_bytes)
                .then_with(|| left.pid.cmp(&right.pid))
        });
        let omitted = items.len().saturating_sub(config.max_processes());
        items.truncate(config.max_processes());
        BoundedList::new(items, omitted)
    }

    fn process_info(&self, pid: u32) -> Option<ProcessInfo> {
        let directory = self.proc_root.join(pid.to_string());
        let stat = fs::read_to_string(directory.join("stat")).ok()?;
        let parsed = parse_process_stat(&stat)?;
        let user_id = fs::read_to_string(directory.join("status"))
            .ok()
            .and_then(|text| parse_process_uid(&text));
        Some(ProcessInfo {
            pid,
            parent_pid: parsed.parent_pid,
            name: parsed.name,
            state: parsed.state,
            threads: parsed.threads,
            resident_bytes: parsed.rss_pages.saturating_mul(ASSUMED_PAGE_BYTES),
            user_id,
        })
    }

    fn ports(&self, config: &MonitorConfig) -> BoundedList<PortInfo> {
        let mut items = Vec::new();
        for (file, protocol, family) in [
            ("tcp", PortProtocol::Tcp, AddressFamily::Ipv4),
            ("tcp6", PortProtocol::Tcp, AddressFamily::Ipv6),
            ("udp", PortProtocol::Udp, AddressFamily::Ipv4),
            ("udp6", PortProtocol::Udp, AddressFamily::Ipv6),
        ] {
            if let Ok(text) = fs::read_to_string(self.proc_root.join("net").join(file)) {
                items.extend(parse_socket_table(&text, protocol, family));
            }
        }
        items.sort_by(|left, right| {
            left.port
                .cmp(&right.port)
                .then_with(|| left.protocol.code().cmp(right.protocol.code()))
                .then_with(|| left.address.cmp(&right.address))
        });
        let omitted = items.len().saturating_sub(config.max_ports());
        items.truncate(config.max_ports());
        BoundedList::new(items, omitted)
    }

    fn services(
        &self,
        config: &MonitorConfig,
        notes: &mut Vec<MonitorNote>,
    ) -> BoundedList<ServiceInfo> {
        let never = || false;
        let arguments = [
            "list-units",
            "--type=service",
            "--all",
            "--no-pager",
            "--plain",
            "--no-legend",
            "--no-ask-password",
        ];
        let output = match self
            .runner
            .run("systemctl", &arguments, COMMAND_TIMEOUT, &never)
        {
            Ok(output) if output.succeeded() => output,
            _ => {
                notes.push(MonitorNote::ServiceInventoryUnavailable);
                return BoundedList::empty();
            }
        };
        let mut items = parse_systemd_services(&output.stdout);
        let omitted = items.len().saturating_sub(config.max_services());
        items.truncate(config.max_services());
        BoundedList::new(items, omitted)
    }
}

impl HostSource for LinuxSource {
    fn platform(&self) -> HostPlatform {
        HostPlatform::Linux
    }

    fn sample(&self, config: &MonitorConfig) -> Result<HostMetrics, Error> {
        let mut notes = Vec::new();
        let cpu = self.cpu_metrics(config, &mut notes)?;
        let memory = self.memory_metrics()?;
        let disks = self.disks(config, &mut notes);
        let interfaces = self.interfaces(config);
        notes.push(MonitorNote::InterfaceAddressesUnavailable);
        let processes = self.processes(config, &mut notes);
        notes.push(MonitorNote::PortHoldersUnavailable);
        let ports = self.ports(config);
        let services = self.services(config, &mut notes);

        Ok(HostMetrics {
            cpu,
            memory,
            disks,
            interfaces,
            processes,
            ports,
            services,
            notes,
        })
    }
}

fn read_required(path: &Path) -> Result<String, Error> {
    fs::read_to_string(path).map_err(|_| Error::Unavailable)
}

fn read_optional_text(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let bounded = bounded_text(&text, 64);
    if bounded.is_empty() {
        None
    } else {
        Some(bounded)
    }
}

fn parse_proc_stat(text: &str) -> Option<(CpuTimes, Vec<CpuTimes>)> {
    let mut aggregate = None;
    let mut per_core = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("cpu") else {
            continue;
        };
        if rest.starts_with(' ') || rest.starts_with('\t') {
            aggregate = parse_cpu_times(rest);
        } else {
            let label = rest.split_whitespace().next().unwrap_or_default();
            if !label.is_empty() && label.chars().all(|character| character.is_ascii_digit()) {
                per_core.extend(parse_cpu_times(&rest[label.len()..]));
            }
        }
    }
    aggregate.map(|aggregate| (aggregate, per_core))
}

fn parse_cpu_times(text: &str) -> Option<CpuTimes> {
    let values = text
        .split_whitespace()
        .take(8)
        .map(|value| value.parse::<u64>().ok())
        .collect::<Option<Vec<u64>>>()?;
    if values.len() < 4 {
        return None;
    }
    Some(CpuTimes {
        total: values.iter().sum(),
        idle: values[3] + values.get(4).copied().unwrap_or(0),
    })
}

fn utilization(previous: Option<CpuTimes>, current: CpuTimes) -> Option<f32> {
    let previous = previous?;
    let total = current.total.saturating_sub(previous.total);
    if total == 0 {
        return None;
    }
    let idle = current.idle.saturating_sub(previous.idle);
    let busy = total.saturating_sub(idle);
    Some(round2(busy as f64 * 100.0 / total as f64))
}

fn round2(value: f64) -> f32 {
    ((value * 100.0).round() / 100.0) as f32
}

fn parse_load_average(text: &str) -> Option<[f32; 3]> {
    let values = text
        .split_whitespace()
        .take(3)
        .map(|value| value.parse::<f32>().ok())
        .collect::<Option<Vec<f32>>>()?;
    if values.len() != 3 {
        return None;
    }
    Some([values[0], values[1], values[2]])
}

fn parse_uptime(text: &str) -> Option<u64> {
    let value = text.split_whitespace().next()?.parse::<f64>().ok()?;
    if value.is_finite() && value >= 0.0 {
        Some(value as u64)
    } else {
        None
    }
}

fn parse_meminfo(text: &str) -> BTreeMap<String, u64> {
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(value) = rest
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        values.insert(key.trim().to_string(), value.saturating_mul(1024));
    }
    values
}

fn percentage(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        round2(part as f64 * 100.0 / whole as f64)
    }
}

fn parse_df(text: &str) -> Vec<DiskMetrics> {
    let mut items = Vec::new();
    for line in text.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let Some(filesystem) = parts.next() else {
            continue;
        };
        if is_virtual_filesystem(filesystem) {
            continue;
        }
        let Some(blocks) = parts.next().and_then(|value| value.parse::<u64>().ok()) else {
            continue;
        };
        let Some(used) = parts.next().and_then(|value| value.parse::<u64>().ok()) else {
            continue;
        };
        let Some(available) = parts.next().and_then(|value| value.parse::<u64>().ok()) else {
            continue;
        };
        let Some(capacity) = parts.next() else {
            continue;
        };
        let mount_point = parts.collect::<Vec<_>>().join(" ");
        if mount_point.is_empty() {
            continue;
        }
        let total_bytes = blocks.saturating_mul(1024);
        let used_bytes = used.saturating_mul(1024);
        let usage_percent = capacity
            .trim_end_matches('%')
            .parse::<u32>()
            .unwrap_or_else(|_| percentage_u32(used, blocks));
        items.push(DiskMetrics {
            filesystem: bounded_text(filesystem, 64),
            mount_point: bounded_text(&mount_point, MAX_TEXT_BYTES),
            total_bytes,
            used_bytes,
            available_bytes: available.saturating_mul(1024),
            usage_percent: usage_percent.min(100),
        });
    }
    items
}

fn is_virtual_filesystem(filesystem: &str) -> bool {
    const VIRTUAL: &[&str] = &[
        "tmpfs",
        "devtmpfs",
        "udev",
        "proc",
        "sysfs",
        "cgroup",
        "cgroup2",
        "securityfs",
        "debugfs",
        "tracefs",
        "pstore",
        "bpf",
        "configfs",
        "fusectl",
        "mqueue",
        "hugetlbfs",
        "autofs",
        "binfmt_misc",
        "rpc_pipefs",
        "nsfs",
    ];
    VIRTUAL.contains(&filesystem)
}

fn percentage_u32(part: u64, whole: u64) -> u32 {
    if whole == 0 {
        0
    } else {
        (part as f64 * 100.0 / whole as f64)
            .round()
            .clamp(0.0, 100.0) as u32
    }
}

fn parse_net_dev(text: &str) -> Vec<NetworkInterface> {
    let mut items = Vec::new();
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if !valid_interface_name(name) {
            continue;
        }
        let values = rest
            .split_whitespace()
            .map(|value| value.parse::<u64>().ok())
            .collect::<Option<Vec<u64>>>();
        let Some(values) = values else {
            continue;
        };
        if values.len() < 16 {
            continue;
        }
        items.push(NetworkInterface {
            name: name.to_string(),
            state: "unknown".to_string(),
            mtu: None,
            speed_mbps: None,
            received_bytes: values[0],
            receive_dropped: values[3],
            receive_errors: values[2],
            transmitted_bytes: values[8],
            transmit_errors: values[10],
            transmit_dropped: values[11],
        });
    }
    items
}

fn valid_interface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '@')
        })
}

struct ParsedProcess {
    name: String,
    state: String,
    parent_pid: u32,
    threads: u64,
    rss_pages: u64,
}

fn parse_process_stat(text: &str) -> Option<ParsedProcess> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let name = bounded_text(&text[open + 1..close], 64);
    let tokens = text[close + 1..].split_whitespace().collect::<Vec<_>>();
    let state = process_state(tokens.first()?.chars().next()?);
    let parent_pid = tokens.get(1)?.parse::<u32>().ok()?;
    let threads = tokens.get(17)?.parse::<u64>().ok()?;
    let rss_pages = tokens.get(21)?.parse::<u64>().ok()?;
    Some(ParsedProcess {
        name,
        state,
        parent_pid,
        threads,
        rss_pages,
    })
}

fn process_state(code: char) -> String {
    match code {
        'R' => "running",
        'S' => "sleeping",
        'D' => "disk-sleep",
        'T' => "stopped",
        't' => "tracing-stop",
        'Z' => "zombie",
        'X' | 'x' => "dead",
        'I' => "idle",
        _ => "unknown",
    }
    .to_string()
}

fn parse_process_uid(text: &str) -> Option<u32> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse::<u32>().ok();
        }
    }
    None
}

fn parse_socket_table(text: &str, protocol: PortProtocol, family: AddressFamily) -> Vec<PortInfo> {
    let mut items = Vec::new();
    for line in text.lines().skip(1) {
        let tokens = line.split_whitespace().collect::<Vec<_>>();
        if tokens.len() < 4 {
            continue;
        }
        let Some((address, port)) = tokens[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port, 16) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        let state = u8::from_str_radix(tokens[3], 16).unwrap_or(0);
        let state = match protocol {
            PortProtocol::Tcp if state == 0x0A => PortState::Listening,
            PortProtocol::Tcp => continue,
            PortProtocol::Udp => PortState::Bound,
        };
        let Some(address) = parse_address(address, family) else {
            continue;
        };
        items.push(PortInfo {
            protocol,
            family,
            address,
            port,
            state,
        });
    }
    items
}

fn parse_address(text: &str, family: AddressFamily) -> Option<String> {
    match family {
        AddressFamily::Ipv4 => parse_ipv4(text).map(|address| address.to_string()),
        AddressFamily::Ipv6 => parse_ipv6(text).map(|address| address.to_string()),
    }
}

fn parse_ipv4(text: &str) -> Option<Ipv4Addr> {
    if text.len() != 8 {
        return None;
    }
    let value = u32::from_str_radix(text, 16).ok()?;
    Some(Ipv4Addr::from(value.swap_bytes()))
}

fn parse_ipv6(text: &str) -> Option<Ipv6Addr> {
    if text.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    let (chunks, _) = text.as_bytes().as_chunks::<8>();
    let (targets, _) = bytes.as_chunks_mut::<4>();
    for (chunk, target) in chunks.iter().zip(targets.iter_mut()) {
        let chunk = std::str::from_utf8(chunk).ok()?;
        let value = u32::from_str_radix(chunk, 16).ok()?.swap_bytes();
        target.copy_from_slice(&value.to_be_bytes());
    }
    Some(Ipv6Addr::from(bytes))
}

fn parse_systemd_services(text: &str) -> Vec<ServiceInfo> {
    let mut items = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(unit) = parts.next() else {
            continue;
        };
        if !unit.ends_with(".service") {
            continue;
        }
        let load = parts.next().unwrap_or("unknown");
        let active = parts.next().unwrap_or("unknown");
        let sub = parts.next().unwrap_or("unknown");
        let description = parts.collect::<Vec<_>>().join(" ");
        items.push(ServiceInfo {
            unit: bounded_text(unit, 128),
            load: bounded_text(load, 32),
            active: bounded_text(active, 32),
            sub: bounded_text(sub, 32),
            description: bounded_text(&description, MAX_TEXT_BYTES),
        });
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_utilization_uses_the_delta_between_samples() {
        let first = parse_cpu_times("100 0 50 850 0 0 0 0").unwrap();
        let second = parse_cpu_times("200 0 100 1700 0 0 0 0").unwrap();
        assert_eq!(utilization(None, first), None);
        assert_eq!(utilization(Some(first), second), Some(15.0));
        assert_eq!(utilization(Some(second), second), None);
    }

    #[test]
    fn proc_stat_separates_the_aggregate_from_the_cores() {
        let text = "cpu  100 0 50 850 0 0 0 0 0 0\ncpu0 10 0 5 85 0 0 0 0 0 0\ncpu1 20 0 10 170 0 0 0 0 0 0\nintr 12\n";
        let (aggregate, cores) = parse_proc_stat(text).unwrap();
        assert_eq!(aggregate.total, 1000);
        assert_eq!(cores.len(), 2);
        assert_eq!(cores[1].total, 200);
    }

    #[test]
    fn memory_values_are_reported_in_bytes() {
        let text = "MemTotal:       1000 kB\nMemFree:         100 kB\nMemAvailable:    400 kB\nBuffers:          50 kB\nCached:           50 kB\nSwapTotal:       500 kB\nSwapFree:        250 kB\n";
        let values = parse_meminfo(text);
        assert_eq!(values.get("MemTotal"), Some(&1_024_000));
        assert_eq!(percentage(600, 1000), 60.0);
        assert_eq!(percentage(1, 0), 0.0);
    }

    #[test]
    fn df_output_skips_virtual_filesystems_and_keeps_spaces_in_mounts() {
        let text = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000 400 600 40% /home/a b\ntmpfs 100 1 99 1% /run\ndevtmpfs 10 0 10 0% /dev\noverlay 2000 500 1500 25% /\n";
        let items = parse_df(text);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].mount_point, "/home/a b");
        assert_eq!(items[0].total_bytes, 1_024_000);
        assert_eq!(items[0].usage_percent, 40);
        assert_eq!(items[1].filesystem, "overlay");
    }

    #[test]
    fn network_counters_are_parsed_and_named_bounded() {
        let text = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 100 2 0 0 0 0 0 0 200 3 0 0 0 0 0 0\n  eth0: 300 4 1 2 0 0 0 0 400 5 3 4 0 0 0 0\n";
        let items = parse_net_dev(text);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].name, "eth0");
        assert_eq!(items[1].received_bytes, 300);
        assert_eq!(items[1].receive_errors, 1);
        assert_eq!(items[1].transmitted_bytes, 400);
        assert_eq!(items[1].transmit_dropped, 4);
    }

    #[test]
    fn process_stat_tolerates_spaces_and_parentheses_in_the_command() {
        let text = "4242 (weird (name)) S 1 4242 4242 0 -1 4194560 100 0 0 0 10 20 0 0 20 0 7 0 12345 100000 25 18446744073709551615\n";
        let parsed = parse_process_stat(text).unwrap();
        assert_eq!(parsed.name, "weird (name)");
        assert_eq!(parsed.state, "sleeping");
        assert_eq!(parsed.parent_pid, 1);
        assert_eq!(parsed.threads, 7);
        assert_eq!(parsed.rss_pages, 25);
    }

    #[test]
    fn socket_tables_keep_listeners_and_bound_udp_ports() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1 0000000000000000 100 0 0 10 0\n   1: 0100007F:1F91 0100007F:0050 01 00000000:00000000 00:00000000 00000000  1000        0 2 1 0000000000000000 100 0 0 10 0\n";
        let items = parse_socket_table(text, PortProtocol::Tcp, AddressFamily::Ipv4);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].port, 8080);
        assert_eq!(items[0].address, "127.0.0.1");
        assert_eq!(items[0].state, PortState::Listening);

        let udp = "  sl  local_address rem_address   st\n   0: 00000000:0035 00000000:0000 07 00000000:00000000 00:00000000 00000000  0 0 0 2 0000000000000000 0\n";
        let items = parse_socket_table(udp, PortProtocol::Udp, AddressFamily::Ipv4);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].port, 53);
        assert_eq!(items[0].state, PortState::Bound);
    }

    #[test]
    fn ipv6_addresses_are_decoded_from_the_proc_byte_order() {
        assert_eq!(
            parse_ipv6("00000000000000000000000001000000"),
            Some(Ipv6Addr::LOCALHOST)
        );
        assert_eq!(parse_ipv6("short"), None);
    }

    #[test]
    fn systemd_units_keep_their_state_and_description() {
        let text = "ssh.service loaded active running OpenBSD Secure Shell server\ncron.service loaded failed failed Regular background program processing daemon\nnot-a-unit\n";
        let items = parse_systemd_services(text);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].unit, "ssh.service");
        assert_eq!(items[0].active, "active");
        assert_eq!(items[0].description, "OpenBSD Secure Shell server");
        assert_eq!(items[1].sub, "failed");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_source_samples_the_running_host() {
        let source = LinuxSource::new();
        assert_eq!(source.platform(), HostPlatform::Linux);
        let metrics = source
            .sample(&MonitorConfig::default())
            .expect("the Linux host sample");
        assert!(metrics.memory.total_bytes > 0);
        assert!(!metrics.processes.is_empty());
        assert!(metrics.cpu.core_count > 0);
    }
}
