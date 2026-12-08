// SPDX-License-Identifier: GPL-3.0-only

//! P22 monitoring demand and watch-cap regression.

use termera_domain::{Error, Owner, TenantId, UserId};
use termera_ops::{MAX_MONITORED_OWNERS, Monitor, MonitorConfig};

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

#[test]
fn watches_are_bounded_and_the_monitor_returns_to_idle() {
    let monitor = Monitor::new(MonitorConfig::default()).unwrap();
    let mut watches = Vec::new();
    for user in 1..=MAX_MONITORED_OWNERS as u128 {
        watches.push(monitor.watch(owner(user)).unwrap());
    }
    assert_eq!(monitor.watched_owners(), MAX_MONITORED_OWNERS);
    assert_eq!(monitor.active_watches(), MAX_MONITORED_OWNERS);
    assert_eq!(
        monitor.watch(owner(MAX_MONITORED_OWNERS as u128 + 1)).err(),
        Some(Error::ResourceExhausted)
    );

    drop(watches);
    assert!(monitor.is_idle());
    assert_eq!(monitor.watched_owners(), 0);
    assert_eq!(monitor.active_watches(), 0);
    assert_eq!(
        monitor.audit().entries(owner(1), 0)[0].action(),
        "monitor.started"
    );
}
