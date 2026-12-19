// SPDX-License-Identifier: GPL-3.0-only

//! Local overview only. Never collect command lines, MACs, IPs or account data.

use super::{
    CpuMetrics, Error, HostMetrics, HostPlatform, HostSource, MonitorConfig, MonitorNote, Mutex,
    lock,
};

#[derive(Default)]
pub(super) struct WindowsSource {
    previous: Mutex<Option<[u64; 3]>>,
}

fn utilization(previous: [u64; 3], [idle, kernel, user]: [u64; 3]) -> Option<f32> {
    // The Windows kernel time includes the idle threads.
    let total = kernel
        .checked_sub(previous[1])?
        .checked_add(user.checked_sub(previous[2])?)?;
    let busy = total.checked_sub(idle.checked_sub(previous[0])?)?;
    (total != 0).then(|| 100.0 * (busy as f64 / total as f64) as f32)
}

impl HostSource for WindowsSource {
    fn platform(&self) -> HostPlatform {
        HostPlatform::Windows
    }

    fn sample(&self, config: &MonitorConfig) -> Result<HostMetrics, Error> {
        let memory = counters::memory()?;
        let interfaces = counters::interfaces(config.max_interfaces())?;
        let now = counters::cpu()?;
        let overall_percent = lock(&self.previous)
            .replace(now)
            .and_then(|before| utilization(before, now));
        let mut notes = vec![MonitorNote::SummaryOnly];
        if overall_percent.is_none() {
            notes.push(MonitorNote::CpuBaseline);
        }
        Ok(HostMetrics {
            cpu: CpuMetrics {
                overall_percent,
                ..CpuMetrics::default()
            },
            memory,
            interfaces,
            notes,
            ..HostMetrics::default()
        })
    }
}

#[allow(unsafe_code)]
mod counters {
    use super::super::{BoundedList, Error, MemoryMetrics, NetworkInterface};
    use std::{io, ptr};
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, FILETIME},
        NetworkManagement::{
            IpHelper::{
                FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_ROW2, MIB_IF_TABLE2,
            },
            Ndis::IfOperStatusUp,
        },
        System::{
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::GetSystemTimes,
        },
    };

    fn windows_error(code: u32) -> Error {
        if code == ERROR_ACCESS_DENIED {
            Error::PermissionDenied
        } else {
            Error::Unavailable
        }
    }

    fn last_error() -> Error {
        windows_error(
            io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or_default() as u32,
        )
    }

    pub(super) fn cpu() -> Result<[u64; 3], Error> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        // SAFETY: Three distinct writable FILETIME outputs, read only on success.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return Err(last_error());
        }
        Ok([idle, kernel, user]
            .map(|time| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)))
    }

    pub(super) fn memory() -> Result<MemoryMetrics, Error> {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: dwLength describes the live, writable SDK structure exactly.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return Err(last_error());
        }
        let total = status.ullTotalPhys;
        let available = status.ullAvailPhys;
        let used = total
            .checked_sub(available)
            .filter(|_| total > 0)
            .ok_or(Error::Unavailable)?;
        Ok(MemoryMetrics {
            total_bytes: total,
            available_bytes: available,
            used_bytes: used,
            usage_percent: (100.0 * used as f64 / total as f64) as f32,
            ..MemoryMetrics::default()
        })
    }

    struct Table(*mut MIB_IF_TABLE2);
    impl Drop for Table {
        fn drop(&mut self) {
            // SAFETY: GetIfTable2 transfers one allocation, released exactly once.
            unsafe { FreeMibTable(self.0.cast()) }
        }
    }

    pub(super) fn interfaces(limit: usize) -> Result<BoundedList<NetworkInterface>, Error> {
        let mut raw = ptr::null_mut();
        // SAFETY: raw is a writable out pointer. No borrowed rows escape Table.
        let code = unsafe { GetIfTable2(&mut raw) };
        if code != 0 || raw.is_null() {
            return Err(windows_error(code));
        }
        let table = Table(raw);
        // SAFETY: On success the SDK guarantees NumEntries consecutive rows
        // starting at Table, accounting for padding before the variable array.
        let (count, start) = unsafe {
            (
                (*table.0).NumEntries as usize,
                ptr::addr_of!((*table.0).Table).cast::<MIB_IF_ROW2>(),
            )
        };
        let mut result = Vec::new();
        let mut omitted = count.saturating_sub(4096);
        for index in 0..count.min(4096) {
            // SAFETY: index is within the reported allocation and Table is live.
            let row = unsafe { &*start.add(index) };
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK || row.OperStatus != IfOperStatusUp {
                continue;
            }
            if result.len() == limit {
                omitted += 1;
                continue;
            }
            result.push(NetworkInterface {
                name: format!("if{}", row.InterfaceIndex),
                state: "up".to_owned(),
                mtu: Some(u64::from(row.Mtu)),
                received_bytes: row.InOctets,
                transmitted_bytes: row.OutOctets,
                receive_errors: row.InErrors,
                transmit_errors: row.OutErrors,
                receive_dropped: row.InDiscards,
                transmit_dropped: row.OutDiscards,
                ..NetworkInterface::default()
            });
        }
        Ok(BoundedList::new(result, omitted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kernel_includes_idle_and_invalid_deltas_restart_the_baseline() {
        let base = [100, 200, 30];
        assert_eq!(utilization(base, [130, 240, 50]), Some(50.0));
        for sample in [base, [99, 220, 40], [200, 240, 40], [100, 190, 100]] {
            assert_eq!(utilization(base, sample), None);
        }
    }
}
