// SPDX-License-Identifier: GPL-3.0-only

//! Classification of tool risk, shell commands and SQL statements.
//!
//! The classifier is a conservative heuristic. It informs the approval policy
//! and the confirmation preview; it never grants permission by itself, and an
//! unrecognised command is treated as a mutation.

use termera_domain::Error;

/// Longest command or statement inspected.
pub const MAX_COMMAND_CHARS: usize = 8_192;
/// Most reasons retained for one classification.
pub const MAX_COMMAND_REASONS: usize = 8;

/// The risk of one operation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RiskClass {
    ReadOnly,
    Mutating,
    Destructive,
}

impl RiskClass {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Mutating => "mutating",
            Self::Destructive => "destructive",
        }
    }

    pub const fn requires_confirmation(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }
}

/// A risk class with the signals that produced it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskAssessment {
    risk: RiskClass,
    reasons: Vec<&'static str>,
}

impl RiskAssessment {
    pub fn new(risk: RiskClass, reasons: Vec<&'static str>) -> Self {
        let mut bounded = Vec::new();
        for reason in reasons {
            if bounded.len() >= MAX_COMMAND_REASONS {
                break;
            }
            if !bounded.contains(&reason) {
                bounded.push(reason);
            }
        }
        Self {
            risk,
            reasons: bounded,
        }
    }

    pub const fn risk(&self) -> RiskClass {
        self.risk
    }

    pub fn reasons(&self) -> &[&'static str] {
        &self.reasons
    }

    /// The stable one-line explanation shown before confirmation.
    pub fn summary(&self) -> String {
        if self.reasons.is_empty() {
            return self.risk.code().to_owned();
        }
        format!("{} ({})", self.risk.code(), self.reasons.join(", "))
    }
}

const READ_ONLY_COMMANDS: [&str; 33] = [
    "ls", "cat", "head", "tail", "wc", "grep", "rg", "ps", "df", "du", "free", "uptime", "uname",
    "whoami", "id", "hostname", "date", "echo", "printf", "env", "which", "stat", "file", "sort",
    "uniq", "cut", "tr", "diff", "less", "more", "pwd", "tree", "jq",
];

const READ_ONLY_NETWORK: [&str; 5] = ["ss", "netstat", "ping", "dig", "nslookup"];

const DESTRUCTIVE_COMMANDS: [&str; 30] = [
    "rm",
    "rmdir",
    "dd",
    "fdisk",
    "parted",
    "shred",
    "truncate",
    "shutdown",
    "reboot",
    "poweroff",
    "halt",
    "init",
    "kill",
    "killall",
    "pkill",
    "useradd",
    "userdel",
    "usermod",
    "passwd",
    "chmod",
    "chown",
    "chgrp",
    "mount",
    "umount",
    "iptables",
    "ip6tables",
    "nft",
    "ufw",
    "firewall-cmd",
    "crontab",
];

/// Classify one shell command. Unknown words escalate to a mutation.
pub fn classify_command(command: &str) -> Result<RiskAssessment, Error> {
    if command.trim().is_empty()
        || command.len() > MAX_COMMAND_CHARS
        || command
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
    {
        return Err(Error::InvalidInput);
    }
    let mut risk = RiskClass::ReadOnly;
    let mut reasons: Vec<&'static str> = Vec::new();
    for segment in
        command.split(|character: char| matches!(character, ';' | '&' | '|' | '\n' | '`'))
    {
        let (segment_risk, segment_reasons) = classify_segment(segment)?;
        risk = risk.max(segment_risk);
        for reason in segment_reasons {
            if reasons.len() < MAX_COMMAND_REASONS && !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
    }
    if reasons.is_empty() {
        reasons.push("read_only_command");
    }
    Ok(RiskAssessment::new(risk, reasons))
}

/// Classify one SQL statement list. Each statement raises the overall risk.
pub fn classify_sql(sql: &str) -> Result<RiskAssessment, Error> {
    if sql.trim().is_empty()
        || sql.len() > MAX_COMMAND_CHARS
        || sql
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
    {
        return Err(Error::InvalidInput);
    }
    let mut risk = RiskClass::ReadOnly;
    let mut reasons: Vec<&'static str> = Vec::new();
    for statement in sql.split(';') {
        let Some(keyword) = first_keyword(statement) else {
            continue;
        };
        let (statement_risk, reason) = match keyword.as_str() {
            "select" | "show" | "describe" | "desc" | "explain" | "pragma" | "values" => {
                (RiskClass::ReadOnly, "read_only_command")
            }
            // A CTE can wrap a write; keep it a mutation unless the adapter
            // proves the statement read-only.
            "with" | "insert" | "update" | "delete" | "replace" | "merge" | "upsert" | "alter"
            | "comment" | "create" | "rename" => (RiskClass::Mutating, "write_command"),
            "drop" | "truncate" => (RiskClass::Destructive, "delete_data"),
            "grant" | "revoke" => (RiskClass::Destructive, "privilege_change"),
            _ => (RiskClass::Mutating, "unclassified_statement"),
        };
        risk = risk.max(statement_risk);
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    if reasons.is_empty() {
        reasons.push("read_only_command");
    }
    Ok(RiskAssessment::new(risk, reasons))
}

fn classify_segment(segment: &str) -> Result<(RiskClass, Vec<&'static str>), Error> {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok((RiskClass::ReadOnly, Vec::new()));
    }
    let mut risk = RiskClass::ReadOnly;
    let mut reasons: Vec<&'static str> = Vec::new();
    let mut index = 0_usize;
    let mut assignments = 0_usize;
    while index < tokens.len() && is_assignment(tokens[index]) {
        assignments += 1;
        index += 1;
    }
    if index >= tokens.len() {
        if assignments > 0 {
            return Ok((RiskClass::Mutating, vec!["shell_state_change"]));
        }
        return Ok((RiskClass::ReadOnly, Vec::new()));
    }
    if tokens[index] == "sudo" || tokens[index] == "doas" {
        risk = RiskClass::Destructive;
        reasons.push("privilege_escalation");
        index += 1;
        while index < tokens.len() && tokens[index].starts_with('-') {
            index += 1;
        }
    }
    let Some(executable) = tokens.get(index) else {
        return Ok((risk, reasons));
    };
    let executable = executable
        .rsplit('/')
        .next()
        .unwrap_or(executable)
        .to_ascii_lowercase();
    let arguments = &tokens[index + 1..];
    if arguments.iter().any(|argument| argument.contains('>')) {
        risk = risk.max(RiskClass::Mutating);
        reasons.push("redirection");
    }
    match executable.as_str() {
        "find" => {
            if arguments.contains(&"-delete") {
                risk = RiskClass::Destructive;
                reasons.push("delete_data");
            } else if arguments
                .iter()
                .any(|argument| matches!(*argument, "-exec" | "-execdir" | "-ok"))
            {
                risk = RiskClass::Destructive;
                reasons.push("arbitrary_code");
            } else {
                reasons.push("read_only_command");
            }
        }
        "sed" => {
            if arguments
                .iter()
                .any(|argument| argument.starts_with("-i") || *argument == "--in-place")
            {
                risk = risk.max(RiskClass::Mutating);
                reasons.push("write_command");
            } else {
                reasons.push("read_only_command");
            }
        }
        "git" => git_risk(arguments, &mut risk, &mut reasons),
        "docker" | "podman" | "nerdctl" => container_risk(arguments, &mut risk, &mut reasons),
        "kubectl" => kubectl_risk(arguments, &mut risk, &mut reasons),
        "systemctl" => {
            let read_only = arguments.first().is_some_and(|subcommand| {
                matches!(
                    *subcommand,
                    "status"
                        | "show"
                        | "list-units"
                        | "list-timers"
                        | "is-active"
                        | "is-enabled"
                        | "cat"
                )
            });
            if read_only {
                reasons.push("read_only_command");
            } else {
                risk = RiskClass::Destructive;
                reasons.push("service_state_change");
            }
        }
        "curl" | "wget" => {
            let writes = arguments.iter().any(|argument| {
                matches!(
                    *argument,
                    "-X" | "--request"
                        | "-d"
                        | "--data"
                        | "--data-binary"
                        | "-F"
                        | "--form"
                        | "-T"
                        | "--upload-file"
                        | "-O"
                        | "-o"
                        | "--output"
                )
            });
            if writes {
                risk = risk.max(RiskClass::Mutating);
                reasons.push("network_write");
            } else {
                reasons.push("read_only_command");
            }
        }
        "ssh" | "scp" | "sftp" | "rsync" => {
            risk = risk.max(RiskClass::Mutating);
            reasons.push("remote_command");
        }
        "bash" | "sh" | "zsh" | "fish" | "pwsh" | "powershell" | "python" | "python3" | "node"
        | "perl" | "ruby" | "eval" | "exec" | "xargs" => {
            risk = RiskClass::Destructive;
            reasons.push("arbitrary_code");
        }
        _ if DESTRUCTIVE_COMMANDS.contains(&executable.as_str()) => {
            risk = RiskClass::Destructive;
            reasons.push("delete_data");
        }
        _ if READ_ONLY_COMMANDS.contains(&executable.as_str()) => {
            reasons.push("read_only_command");
        }
        _ if READ_ONLY_NETWORK.contains(&executable.as_str()) => {
            reasons.push("read_only_command");
        }
        _ => {
            risk = risk.max(RiskClass::Mutating);
            reasons.push("unclassified_command");
        }
    }
    Ok((risk, reasons))
}

fn git_risk(arguments: &[&str], risk: &mut RiskClass, reasons: &mut Vec<&'static str>) {
    let Some(subcommand) = arguments.first().copied() else {
        reasons.push("read_only_command");
        return;
    };
    let flags = &arguments[1..];
    match subcommand {
        "status" | "log" | "diff" | "show" | "blame" | "grep" | "rev-parse" | "ls-files"
        | "describe" => reasons.push("read_only_command"),
        "push" => {
            if flags
                .iter()
                .any(|flag| matches!(*flag, "--force" | "-f" | "--force-with-lease"))
            {
                *risk = RiskClass::Destructive;
                reasons.push("remote_history_change");
            } else {
                *risk = RiskClass::Mutating;
                reasons.push("remote_write");
            }
        }
        "reset" => {
            if flags.contains(&"--hard") {
                *risk = RiskClass::Destructive;
                reasons.push("discard_changes");
            } else {
                *risk = RiskClass::Mutating;
                reasons.push("write_command");
            }
        }
        "clean" => {
            *risk = RiskClass::Destructive;
            reasons.push("delete_data");
        }
        _ => {
            *risk = RiskClass::Mutating;
            reasons.push("write_command");
        }
    }
}

fn container_risk(arguments: &[&str], risk: &mut RiskClass, reasons: &mut Vec<&'static str>) {
    let Some(subcommand) = arguments.first().copied() else {
        *risk = RiskClass::Mutating;
        reasons.push("unclassified_command");
        return;
    };
    match subcommand {
        "ps" | "images" | "logs" | "inspect" | "version" | "info" | "stats" | "top" | "port"
        | "history" | "diff" => reasons.push("read_only_command"),
        "rm" | "rmi" | "kill" | "prune" | "system" => {
            *risk = RiskClass::Destructive;
            reasons.push("delete_data");
        }
        "stop" | "restart" | "pause" | "unpause" | "run" | "create" | "build" | "pull" | "push" => {
            *risk = RiskClass::Mutating;
            reasons.push("service_state_change");
        }
        _ => {
            *risk = RiskClass::Mutating;
            reasons.push("unclassified_command");
        }
    }
}

fn kubectl_risk(arguments: &[&str], risk: &mut RiskClass, reasons: &mut Vec<&'static str>) {
    let Some(subcommand) = arguments.first().copied() else {
        *risk = RiskClass::Mutating;
        reasons.push("unclassified_command");
        return;
    };
    match subcommand {
        "get" | "describe" | "logs" | "version" | "explain" | "top" => {
            reasons.push("read_only_command");
        }
        "delete" | "drain" | "cordon" | "uncordon" | "exec" | "run" | "cp" => {
            *risk = RiskClass::Destructive;
            reasons.push("delete_data");
        }
        "apply" | "patch" | "replace" | "edit" | "scale" | "rollout" | "label" | "annotate"
        | "taint" | "set" => {
            *risk = RiskClass::Mutating;
            reasons.push("write_command");
        }
        "config" | "auth" | "api-resources" | "api-versions" | "events" | "cluster-info" => {
            reasons.push("read_only_command");
        }
        _ => {
            *risk = RiskClass::Mutating;
            reasons.push("unclassified_command");
        }
    }
}

fn is_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
}

fn first_keyword(statement: &str) -> Option<String> {
    let mut text = statement.trim_start();
    loop {
        if let Some(rest) = text.strip_prefix("--") {
            text = rest
                .split_once('\n')
                .map_or("", |(_, rest)| rest)
                .trim_start();
        } else if let Some(rest) = text.strip_prefix("/*") {
            text = rest
                .split_once("*/")
                .map_or("", |(_, rest)| rest)
                .trim_start();
        } else {
            break;
        }
    }
    let keyword: String = text
        .chars()
        .take_while(|character| character.is_ascii_alphabetic())
        .collect();
    if keyword.is_empty() {
        None
    } else {
        Some(keyword.to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn risk(command: &str) -> RiskClass {
        classify_command(command).unwrap().risk()
    }

    #[test]
    fn read_only_commands_stay_read_only() {
        assert_eq!(risk("ls -la /tmp"), RiskClass::ReadOnly);
        assert_eq!(risk("df -h && free -m"), RiskClass::ReadOnly);
        assert_eq!(risk("git status"), RiskClass::ReadOnly);
        assert_eq!(risk("kubectl get pods -n demo"), RiskClass::ReadOnly);
        assert_eq!(risk("systemctl status sshd"), RiskClass::ReadOnly);
        assert_eq!(
            risk("curl https://example.test/status"),
            RiskClass::ReadOnly
        );
    }

    #[test]
    fn mutations_and_destructive_commands_escalate() {
        assert_eq!(risk("touch /tmp/x"), RiskClass::Mutating);
        assert_eq!(risk("docker restart web"), RiskClass::Mutating);
        assert_eq!(risk("rm -rf /tmp/x"), RiskClass::Destructive);
        assert_eq!(risk("git push --force"), RiskClass::Destructive);
        assert_eq!(risk("git clean -fdx"), RiskClass::Destructive);
        assert_eq!(risk("sudo systemctl restart sshd"), RiskClass::Destructive);
        assert_eq!(risk("echo hi > /tmp/out"), RiskClass::Mutating);
        assert_eq!(risk("bash -c 'rm -rf /'"), RiskClass::Destructive);
        assert_eq!(risk("find . -delete"), RiskClass::Destructive);
        assert_eq!(risk("ls && rm -rf /tmp/x"), RiskClass::Destructive);
    }

    #[test]
    fn command_validation_rejects_unusable_input() {
        assert_eq!(classify_command(""), Err(Error::InvalidInput));
        assert_eq!(classify_command("ls\u{0}"), Err(Error::InvalidInput));
        assert_eq!(
            classify_command(&"x".repeat(MAX_COMMAND_CHARS + 1)),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn sql_statements_are_classified_per_statement() {
        assert_eq!(
            classify_sql("SELECT * FROM users").unwrap().risk(),
            RiskClass::ReadOnly
        );
        assert_eq!(
            classify_sql("-- comment\nSELECT 1; DROP TABLE users")
                .unwrap()
                .risk(),
            RiskClass::Destructive
        );
        assert_eq!(
            classify_sql("INSERT INTO users VALUES (1)").unwrap().risk(),
            RiskClass::Mutating
        );
        assert_eq!(
            classify_sql("TRUNCATE users").unwrap().risk(),
            RiskClass::Destructive
        );
        assert_eq!(
            classify_sql("EXPLAIN SELECT 1").unwrap().risk(),
            RiskClass::ReadOnly
        );
        assert_eq!(
            classify_sql("WITH x AS (SELECT 1) SELECT * FROM x")
                .unwrap()
                .risk(),
            RiskClass::Mutating
        );
    }

    #[test]
    fn assessments_keep_bounded_unique_reasons() {
        let assessment = classify_command("sudo rm -rf /").unwrap();
        assert_eq!(assessment.risk(), RiskClass::Destructive);
        assert!(assessment.reasons().contains(&"privilege_escalation"));
        assert!(assessment.reasons().len() <= MAX_COMMAND_REASONS);
        assert!(assessment.summary().starts_with("destructive"));
    }
}
