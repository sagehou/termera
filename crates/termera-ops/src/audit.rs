// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::VecDeque, sync::Mutex, time::SystemTime};

use termera_domain::Owner;

use crate::{bounded::bounded_text, sync::lock};

/// Maximum entries retained by one in-memory audit log.
pub const MAX_AUDIT_ENTRIES: usize = 256;
const MAX_DETAIL_CHARS: usize = 160;

/// The operation area that produced an audit entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuditCategory {
    Monitoring,
    Diagnostics,
    Firewall,
}

impl AuditCategory {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Monitoring => "monitoring",
            Self::Diagnostics => "diagnostics",
            Self::Firewall => "firewall",
        }
    }
}

/// One owner-scoped, payload-free operation record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuditEntry {
    sequence: u64,
    owner: Owner,
    category: AuditCategory,
    action: &'static str,
    outcome: &'static str,
    detail: Option<String>,
    recorded_at: SystemTime,
}

impl AuditEntry {
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub const fn category(&self) -> AuditCategory {
        self.category
    }

    pub const fn action(&self) -> &'static str {
        self.action
    }

    pub const fn outcome(&self) -> &'static str {
        self.outcome
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    pub const fn recorded_at(&self) -> SystemTime {
        self.recorded_at
    }
}

#[derive(Debug, Default)]
struct AuditState {
    next_sequence: u64,
    entries: VecDeque<AuditEntry>,
}

/// A bounded, owner-scoped history of monitoring, diagnostic, and firewall work.
///
/// Entries carry stable action and outcome codes plus a short detail string.
/// Credentials, secrets, and payload bytes are never recorded.
#[derive(Debug, Default)]
pub struct AuditLog {
    state: Mutex<AuditState>,
}

impl AuditLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends an entry and returns its process-wide sequence number.
    pub fn record(
        &self,
        owner: Owner,
        category: AuditCategory,
        action: &'static str,
        outcome: &'static str,
        detail: Option<String>,
    ) -> u64 {
        let detail = detail.as_deref().and_then(|detail| {
            let bounded = bounded_text(detail, MAX_DETAIL_CHARS);
            if bounded.is_empty() {
                None
            } else {
                Some(bounded)
            }
        });
        let mut state = lock(&self.state);
        state.next_sequence = state.next_sequence.saturating_add(1);
        let sequence = state.next_sequence;
        if state.entries.len() >= MAX_AUDIT_ENTRIES {
            state.entries.pop_front();
        }
        state.entries.push_back(AuditEntry {
            sequence,
            owner,
            category,
            action,
            outcome,
            detail,
            recorded_at: SystemTime::now(),
        });
        sequence
    }

    /// Returns only entries owned by `owner` after `after`.
    pub fn entries(&self, owner: Owner, after: u64) -> Vec<AuditEntry> {
        lock(&self.state)
            .entries
            .iter()
            .filter(|entry| entry.owner == owner && entry.sequence > after)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        lock(&self.state).entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use termera_domain::{TenantId, UserId};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    #[test]
    fn entries_are_owner_scoped_and_ordered() {
        let log = AuditLog::new();
        let first = owner(1);
        let second = owner(2);
        let sequence = log.record(
            first,
            AuditCategory::Diagnostics,
            "diagnostics.check",
            "reachable",
            Some("example.test:443".to_string()),
        );
        log.record(
            second,
            AuditCategory::Firewall,
            "firewall.preview",
            "planned",
            None,
        );

        let first_entries = log.entries(first, 0);
        assert_eq!(first_entries.len(), 1);
        assert_eq!(first_entries[0].sequence(), sequence);
        assert_eq!(first_entries[0].owner(), first);
        assert_eq!(first_entries[0].category(), AuditCategory::Diagnostics);
        assert_eq!(first_entries[0].detail(), Some("example.test:443"));
        assert!(log.entries(second, 0).len() == 1);
        assert!(log.entries(first, sequence).is_empty());
    }

    #[test]
    fn the_ring_keeps_the_newest_entries_and_bounds_detail() {
        let log = AuditLog::new();
        let owner = owner(1);
        for index in 0..(MAX_AUDIT_ENTRIES + 4) {
            log.record(
                owner,
                AuditCategory::Monitoring,
                "monitor.started",
                "active",
                Some(format!("{index}\u{0}{}", "x".repeat(300))),
            );
        }
        let entries = log.entries(owner, 0);
        assert_eq!(entries.len(), MAX_AUDIT_ENTRIES);
        assert_eq!(entries[0].sequence(), 5);
        assert_eq!(entries.last().unwrap().sequence(), 260);
        let detail = entries[0].detail().unwrap();
        assert_eq!(detail.chars().count(), MAX_DETAIL_CHARS);
        assert!(!detail.contains('\u{0}'));
    }
}
