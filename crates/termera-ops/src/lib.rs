// SPDX-License-Identifier: GPL-3.0-only

//! UI-independent host operations for P18 [#17](https://github.com/sagehou/termera/issues/17).
//!
//! The crate provides three explicit services:
//!
//! - [`Monitor`] samples bounded host metrics at a configured interval and only
//!   while at least one consumer holds a [`MonitorWatch`].
//! - [`Diagnostics`] runs TCP reachability checks for targets that the request
//!   owner explicitly authorized, with cancellation, deadlines, and an audit log.
//! - [`Firewall`] previews firewalld or UFW mutations as exact command vectors;
//!   a preview is not an execution, and a plan runs at most once after the
//!   operator confirms it.
//!
//! The Windows sampler uses windows-sys for local host counters. This crate does not
//! depend on Slint, Svelte, or a terminal engine.
#![deny(unsafe_code)]

mod audit;
mod bounded;
mod clock;
mod command;
pub mod diagnostics;
pub mod firewall;
pub mod monitor;
mod platform;
mod sync;

pub use audit::{AuditCategory, AuditEntry, AuditLog, MAX_AUDIT_ENTRIES};
pub use bounded::BoundedList;
pub use command::{
    CommandOutput, CommandRunner, DEFAULT_COMMAND_TIMEOUT, MAX_COMMAND_OUTPUT_BYTES, SystemRunner,
};
pub use diagnostics::{
    DEFAULT_DIAGNOSTIC_TIMEOUT, DiagnosticOptions, DiagnosticOutcome, DiagnosticReport,
    DiagnosticTarget, Diagnostics, MAX_DIAGNOSTIC_SCOPES, MAX_DIAGNOSTIC_TARGETS,
    MAX_DIAGNOSTIC_TIMEOUT, MAX_RESOLVED_ADDRESSES, MIN_DIAGNOSTIC_TIMEOUT, TargetId,
};
pub use firewall::{
    FIREWALL_PLAN_TTL, Firewall, FirewallAction, FirewallApplied, FirewallBackendKind,
    FirewallCapabilities, FirewallChange, FirewallChangeKind, FirewallPlan, FirewallProtocol,
    FirewallRule, FirewallRuleKind, FirewallRuleView, FirewallStatus, MAX_FIREWALL_PLANS,
    MAX_FIREWALL_RULES,
};
pub use monitor::{
    AddressFamily, CpuMetrics, DEFAULT_MAX_CORES, DEFAULT_MAX_DISKS, DEFAULT_MAX_INTERFACES,
    DEFAULT_MAX_PORTS, DEFAULT_MAX_PROCESSES, DEFAULT_MAX_SERVICES, DEFAULT_MONITOR_INTERVAL,
    DiskMetrics, HostSnapshot, MAX_CORES_LIMIT, MAX_DISKS_LIMIT, MAX_INTERFACES_LIMIT,
    MAX_MONITOR_INTERVAL, MAX_MONITORED_OWNERS, MAX_PORTS_LIMIT, MAX_PROCESSES_LIMIT,
    MAX_SERVICES_LIMIT, MIN_MONITOR_INTERVAL, MemoryMetrics, Monitor, MonitorConfig, MonitorNote,
    MonitorReading, MonitorWatch, NetworkInterface, PortInfo, PortProtocol, PortState, ProcessInfo,
    ServiceInfo,
};
pub use platform::HostPlatform;
