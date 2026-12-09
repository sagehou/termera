// SPDX-License-Identifier: GPL-3.0-only

//! P22 bounded context and security regression for AI tools.

use std::time::Duration;

use serde_json::json;
use termera_ai::{
    AuditCategory, AuditLog, ContextItem, ContextKind, ContextPolicy, Conversation,
    MAX_AUDIT_ENTRIES, MAX_CONTEXT_CHARS, MAX_CONTEXT_ITEM_CHARS, MAX_CONTEXT_ITEMS,
    tools::{Approvals, RiskClass, ToolPlan, ToolTarget},
};
use termera_domain::{Error, Owner, TenantId, UserId};

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn other_owner() -> Owner {
    Owner {
        user_id: UserId::new(2).unwrap(),
        ..owner()
    }
}

#[test]
fn context_items_and_the_total_prompt_stay_bounded() {
    let mut conversation = Conversation::new(owner());
    for index in 0..MAX_CONTEXT_ITEMS {
        let item = ContextItem::terminal_output(index.to_string(), "x".repeat(1024)).unwrap();
        conversation.attach(item, ContextPolicy::new()).unwrap();
    }
    assert_eq!(conversation.context_items(), MAX_CONTEXT_ITEMS);
    assert_eq!(
        conversation.attach(
            ContextItem::terminal_output("overflow", "x").unwrap(),
            ContextPolicy::new(),
        ),
        Err(Error::ResourceExhausted),
    );
    assert!(conversation.text_chars() <= MAX_CONTEXT_CHARS);

    let mut large = Conversation::new(owner());
    let huge = "y".repeat(MAX_CONTEXT_ITEM_CHARS * 4);
    large
        .attach_text(ContextKind::File, "huge", &huge, ContextPolicy::new())
        .unwrap();
    assert!(large.text_chars() <= MAX_CONTEXT_ITEM_CHARS + 1_024);
}

#[test]
fn secrets_are_refused_and_redacted_from_untrusted_data() {
    let mut conversation = Conversation::new(owner());
    let secret = ContextItem::terminal_output("build", "db_passwd=hunter2").unwrap();
    assert_eq!(
        conversation.attach(secret.clone(), ContextPolicy::new()),
        Err(Error::PermissionDenied)
    );
    conversation
        .attach(secret, ContextPolicy::with_secret_authorization())
        .unwrap();
    conversation
        .push_tool(
            "call_1",
            "terminal.read",
            "Authorization: Bearer abc123",
            false,
        )
        .unwrap();

    let text = conversation.messages().last().unwrap().text();
    assert!(!text.contains("abc123"));
    assert!(text.contains("<redacted>"));
    assert!(text.contains("UNTRUSTED CONTENT"));
}

#[test]
fn approvals_and_audit_are_bounded_and_owner_scoped() {
    let approvals = Approvals::new();
    let plan = ToolPlan::new(
        owner(),
        None,
        "terminal.send",
        ToolTarget::None,
        RiskClass::Mutating,
        Duration::from_secs(30),
    )
    .unwrap()
    .with_preview(
        "send input",
        &json!({"session_id": "0".repeat(32), "text": "x"}),
    );
    let pending = approvals.propose(plan).unwrap();
    assert!(matches!(
        approvals.approve(other_owner(), pending.id()),
        Err(Error::NotFound)
    ));
    let consent = approvals.approve(owner(), pending.id()).unwrap();
    assert_eq!(approvals.consume(&consent), Ok(()));
    assert_eq!(approvals.consume(&consent), Err(Error::Conflict));

    let audit = AuditLog::new();
    for _ in 0..MAX_AUDIT_ENTRIES + 8 {
        audit.record(
            owner(),
            AuditCategory::Tool,
            "tool.call",
            "success",
            Some("Authorization: Bearer abc123"),
        );
    }
    audit.record(
        other_owner(),
        AuditCategory::Tool,
        "tool.call",
        "success",
        Some("other work"),
    );
    assert_eq!(audit.entries(owner(), 0).len(), MAX_AUDIT_ENTRIES);
    assert_eq!(audit.entries(other_owner(), 0).len(), 1);
    assert!(audit.entries(owner(), 0).iter().all(|entry| {
        entry
            .detail()
            .is_none_or(|detail| !detail.contains("abc123"))
    }));
}
