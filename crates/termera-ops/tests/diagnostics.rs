// SPDX-License-Identifier: GPL-3.0-only

//! Authorized connectivity diagnostics through the public service contract.

use std::{
    net::TcpListener,
    time::{Duration, Instant},
};

use termera_domain::{Error, Owner, RequestContext, TenantId, UserId};
use termera_ops::{DiagnosticOptions, DiagnosticOutcome, DiagnosticTarget, Diagnostics, TargetId};

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn target(id: u64, host: &str, port: u16) -> DiagnosticTarget {
    DiagnosticTarget::new(
        TargetId::new(id).unwrap(),
        format!("target-{id}"),
        host,
        port,
    )
    .unwrap()
}

#[test]
fn a_loopback_listener_is_reachable_for_its_owner_only() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let diagnostics = Diagnostics::new();
    let first = owner(1);
    let second = owner(2);
    diagnostics
        .authorize(first, vec![target(7, "127.0.0.1", port)])
        .unwrap();

    let never = || false;
    let request = RequestContext::new(first, Instant::now() + Duration::from_secs(5), &never);
    let report = diagnostics
        .check(
            request,
            TargetId::new(7).unwrap(),
            DiagnosticOptions::default(),
        )
        .unwrap();
    assert_eq!(report.outcome, DiagnosticOutcome::Reachable);
    assert!(report.elapsed > Duration::ZERO);

    let foreign = RequestContext::new(second, Instant::now() + Duration::from_secs(5), &never);
    assert_eq!(
        diagnostics.check(
            foreign,
            TargetId::new(7).unwrap(),
            DiagnosticOptions::default()
        ),
        Err(Error::NotFound)
    );
    assert!(diagnostics.targets(second).is_empty());

    let entries = diagnostics.audit().entries(first, 0);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].action(), "diagnostics.check");
    assert_eq!(entries[1].outcome(), "reachable");
    assert!(entries[1].detail().unwrap().contains("127.0.0.1"));
    assert!(diagnostics.audit().entries(second, 0).len() == 1);
    assert_eq!(
        diagnostics.audit().entries(second, 0)[0].outcome(),
        "not_authorized"
    );
    drop(listener);
}

#[test]
fn an_unauthorized_target_is_never_resolved_or_connected() {
    let diagnostics = Diagnostics::new();
    let owner = owner(1);
    diagnostics.authorize(owner, Vec::new()).unwrap();
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &never);
    assert_eq!(
        diagnostics.check(
            request,
            TargetId::new(99).unwrap(),
            DiagnosticOptions::default()
        ),
        Err(Error::NotFound)
    );
    assert_eq!(
        diagnostics.audit().entries(owner, 0)[1].outcome(),
        "not_authorized"
    );
}

#[test]
fn cancellation_and_expired_deadlines_stop_before_any_io() {
    let diagnostics = Diagnostics::new();
    let owner = owner(1);
    diagnostics
        .authorize(owner, vec![target(1, "127.0.0.1", 9)])
        .unwrap();

    let cancelled = || true;
    let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &cancelled);
    assert_eq!(
        diagnostics.check(
            request,
            TargetId::new(1).unwrap(),
            DiagnosticOptions::default()
        ),
        Err(Error::Cancelled)
    );

    let never = || false;
    let expired = RequestContext::new(owner, Instant::now() - Duration::from_secs(1), &never);
    assert_eq!(
        diagnostics.check(
            expired,
            TargetId::new(1).unwrap(),
            DiagnosticOptions::default()
        ),
        Err(Error::DeadlineExceeded)
    );
}

#[test]
fn reauthorization_replaces_the_scope_and_revoke_removes_it() {
    let diagnostics = Diagnostics::new();
    let owner = owner(1);
    diagnostics
        .authorize(owner, vec![target(1, "127.0.0.1", 9)])
        .unwrap();
    diagnostics
        .authorize(owner, vec![target(2, "127.0.0.1", 9)])
        .unwrap();
    assert_eq!(diagnostics.targets(owner).len(), 1);
    assert_eq!(
        diagnostics.targets(owner)[0].id(),
        TargetId::new(2).unwrap()
    );
    assert!(diagnostics.revoke(owner));
    assert!(!diagnostics.revoke(owner));
    assert!(diagnostics.targets(owner).is_empty());
}

#[test]
fn options_reject_out_of_range_timeouts() {
    assert_eq!(
        DiagnosticOptions::new(Duration::from_millis(1)),
        Err(Error::InvalidInput)
    );
    assert!(DiagnosticOptions::new(Duration::from_secs(1)).is_ok());
}
