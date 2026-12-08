// SPDX-License-Identifier: GPL-3.0-only

//! Firewall preview and confirmation behavior through the public service contract.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use termera_domain::{Error, Owner, RequestContext, TenantId, UserId};
use termera_ops::{
    CommandOutput, CommandRunner, Firewall, FirewallAction, FirewallBackendKind, FirewallChange,
    FirewallProtocol, FirewallRule,
};

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn ok(stdout: &str) -> CommandOutput {
    CommandOutput {
        stdout: stdout.to_string(),
        stderr: String::new(),
        status: Some(0),
        output_truncated: false,
    }
}

#[derive(Default)]
struct RecordingRunner {
    calls: Mutex<Vec<(String, Vec<String>)>>,
    responses: Mutex<VecDeque<Result<CommandOutput, Error>>>,
}

impl RecordingRunner {
    fn new(responses: Vec<Result<CommandOutput, Error>>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into()),
        })
    }

    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl CommandRunner for RecordingRunner {
    fn run(
        &self,
        program: &str,
        arguments: &[&str],
        _timeout: Duration,
        _cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<CommandOutput, Error> {
        self.calls.lock().unwrap().push((
            program.to_string(),
            arguments.iter().map(|value| (*value).to_string()).collect(),
        ));
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(ok("")))
    }
}

fn never() -> bool {
    false
}

#[test]
fn preview_shows_exact_commands_and_apply_runs_them_once() {
    let runner = RecordingRunner::new(Vec::new());
    let firewall = Firewall::with_runner(FirewallBackendKind::Firewalld, runner.clone());
    let request = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let rule = FirewallRule::port(FirewallAction::Allow, 8443, FirewallProtocol::Tcp).unwrap();
    let plan = firewall
        .preview(request, FirewallChange::apply(rule))
        .unwrap();
    assert!(runner.calls().is_empty(), "preview must not mutate the host");
    assert_eq!(
        plan.commands().to_vec(),
        vec![
            vec![
                "firewall-cmd".to_string(),
                "--permanent".to_string(),
                "--add-port=8443/tcp".to_string()
            ],
            vec!["firewall-cmd".to_string(), "--reload".to_string()]
        ]
    );
    assert!(plan.effect().contains("8443"));
    assert!(plan.effect().contains("default zone"));
    let applied = firewall.apply(request, plan).unwrap();
    assert_eq!(applied.steps, 2);
    assert_eq!(runner.calls().len(), 2);
    assert_eq!(firewall.pending_plans(), 0);
    let entries = firewall.audit().entries(owner(1), 0);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].outcome(), "applied");
}

#[test]
fn ufw_deny_and_delete_plans_are_exact() {
    let runner = RecordingRunner::new(Vec::new());
    let firewall = Firewall::with_runner(FirewallBackendKind::Ufw, runner.clone());
    let request = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let deny = FirewallRule::port(FirewallAction::Deny, 25, FirewallProtocol::Tcp).unwrap();
    let plan = firewall
        .preview(request, FirewallChange::apply(deny))
        .unwrap();
    assert_eq!(
        plan.commands().to_vec(),
        vec![vec![
            "ufw".to_string(),
            "deny".to_string(),
            "25/tcp".to_string()
        ]]
    );
    assert!(plan.effect().contains("Deny"));
    firewall.apply(request, plan).unwrap();
    assert_eq!(
        runner.calls().to_vec(),
        vec![(
            "ufw".to_string(),
            vec!["deny".to_string(), "25/tcp".to_string()]
        )]
    );

    let allow = FirewallRule::port(FirewallAction::Allow, 25, FirewallProtocol::Tcp).unwrap();
    let plan = firewall
        .preview(request, FirewallChange::remove(allow))
        .unwrap();
    assert_eq!(
        plan.commands().to_vec(),
        vec![vec![
            "ufw".to_string(),
            "delete".to_string(),
            "allow".to_string(),
            "25/tcp".to_string()
        ]]
    );
}

#[test]
fn a_foreign_owner_cannot_execute_a_plan() {
    let runner = RecordingRunner::new(Vec::new());
    let firewall = Firewall::with_runner(FirewallBackendKind::Firewalld, runner.clone());
    let first = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let second = RequestContext::new(
        owner(2),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let rule = FirewallRule::service(FirewallAction::Allow, "ssh").unwrap();
    let plan = firewall
        .preview(first, FirewallChange::apply(rule))
        .unwrap();
    assert_eq!(
        firewall.apply(second, plan),
        Err(Error::PermissionDenied)
    );
    assert!(runner.calls().is_empty());
    assert_eq!(firewall.pending_plans(), 1);
}

#[test]
fn a_permission_failure_is_mapped_and_audited() {
    let runner = RecordingRunner::new(vec![Ok(CommandOutput {
        stdout: String::new(),
        stderr: "ERROR: You must be root to run this command".to_string(),
        status: Some(1),
        output_truncated: false,
    })]);
    let firewall = Firewall::with_runner(FirewallBackendKind::Firewalld, runner);
    let request = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let rule = FirewallRule::port(FirewallAction::Allow, 8080, FirewallProtocol::Tcp).unwrap();
    let plan = firewall
        .preview(request, FirewallChange::apply(rule))
        .unwrap();
    assert_eq!(firewall.apply(request, plan), Err(Error::PermissionDenied));
    assert_eq!(
        firewall.audit().entries(owner(1), 0)[1].outcome(),
        "permission_denied"
    );
}

#[test]
fn firewalld_rejects_deny_rules_before_a_plan_exists() {
    let runner = RecordingRunner::new(Vec::new());
    let firewall = Firewall::with_runner(FirewallBackendKind::Firewalld, runner);
    let request = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let rule = FirewallRule::port(FirewallAction::Deny, 8080, FirewallProtocol::Tcp).unwrap();
    assert!(matches!(
        firewall.preview(request, FirewallChange::apply(rule)),
        Err(Error::Unsupported)
    ));
    assert_eq!(firewall.pending_plans(), 0);
}

#[test]
fn status_requires_successful_read_only_commands() {
    let runner = RecordingRunner::new(vec![
        Ok(ok("running\n")),
        Ok(ok("22/tcp\n")),
        Ok(ok("ssh\n")),
    ]);
    let firewall = Firewall::with_runner(FirewallBackendKind::Firewalld, runner.clone());
    let request = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &never,
    );
    let status = firewall.status(request).unwrap();
    assert!(status.enabled);
    assert_eq!(status.rules.len(), 2);
    assert_eq!(runner.calls().len(), 3);
}
