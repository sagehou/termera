// SPDX-License-Identifier: GPL-3.0-only

//! A bounded, owner-scoped history of AI, tool and MCP work.

use std::{collections::VecDeque, sync::Mutex, time::SystemTime};

use termera_domain::Owner;

use crate::{
    bounded::{MAX_DETAIL_CHARS, bounded_text, single_line},
    redact::redact_text,
    sync::lock,
};

/// Maximum entries retained by one audit log.
pub const MAX_AUDIT_ENTRIES: usize = 256;

/// The area that produced an audit entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuditCategory {
    Provider,
    Tool,
    Approval,
    Mcp,
    Skill,
    Context,
}

impl AuditCategory {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Tool => "tool",
            Self::Approval => "approval",
            Self::Mcp => "mcp",
            Self::Skill => "skill",
            Self::Context => "context",
        }
    }
}

/// One owner-scoped record without prompt text, arguments, or credentials.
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
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn owner(&self) -> Owner {
        self.owner
    }

    pub fn category(&self) -> AuditCategory {
        self.category
    }

    pub fn action(&self) -> &'static str {
        self.action
    }

    pub fn outcome(&self) -> &'static str {
        self.outcome
    }

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    pub fn recorded_at(&self) -> SystemTime {
        self.recorded_at
    }
}

#[derive(Debug, Default)]
struct AuditState {
    next_sequence: u64,
    entries: VecDeque<AuditEntry>,
}

/// A bounded, owner-scoped history of provider, tool, approval, MCP and skill
/// activity.
///
/// Entries carry stable action and outcome codes plus a short, redacted detail
/// string. Prompt text, tool arguments, tool output, and credentials are never
/// recorded.
#[derive(Debug, Default)]
pub struct AuditLog {
    state: Mutex<AuditState>,
}

impl AuditLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append an entry and return its process-wide sequence number.
    pub fn record(
        &self,
        owner: Owner,
        category: AuditCategory,
        action: &'static str,
        outcome: &'static str,
        detail: Option<&str>,
    ) -> u64 {
        let detail = detail.and_then(|detail| {
            let redacted = redact_text(detail);
            let line = single_line(&redacted, MAX_DETAIL_CHARS);
            let bounded = bounded_text(&line, MAX_DETAIL_CHARS);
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

    /// Return only the entries owned by `owner` after `after`.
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
            AuditCategory::Tool,
            "tool.call",
            "ok",
            Some("terminal.read"),
        );
        log.record(
            second,
            AuditCategory::Provider,
            "provider.request",
            "ok",
            None,
        );

        let entries = log.entries(first, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sequence(), sequence);
        assert_eq!(entries[0].owner(), first);
        assert_eq!(entries[0].category(), AuditCategory::Tool);
        assert_eq!(entries[0].detail(), Some("terminal.read"));
        assert_eq!(log.entries(second, 0).len(), 1);
        assert!(log.entries(first, sequence).is_empty());
    }

    #[test]
    fn details_are_redacted_and_bounded() {
        let log = AuditLog::new();
        let owner = owner(1);
        log.record(
            owner,
            AuditCategory::Approval,
            "approval.granted",
            "approved",
            Some("api_key=hunter2\nsecond line"),
        );
        let entry = &log.entries(owner, 0)[0];
        let detail = entry.detail().unwrap();
        assert!(!detail.contains("hunter2"));
        assert!(!detail.contains('\n'));
        assert!(detail.starts_with("api_key=<redacted>"));
    }

    #[test]
    fn the_ring_keeps_the_newest_entries() {
        let log = AuditLog::new();
        for index in 0..(MAX_AUDIT_ENTRIES + 4) {
            log.record(
                owner(1),
                AuditCategory::Mcp,
                "mcp.call",
                "ok",
                Some(&format!("tool-{index}")),
            );
        }
        let entries = log.entries(owner(1), 0);
        assert_eq!(entries.len(), MAX_AUDIT_ENTRIES);
        assert_eq!(entries[0].sequence(), 5);
        assert_eq!(entries.last().unwrap().sequence(), 260);
    }
}
