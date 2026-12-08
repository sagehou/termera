// SPDX-License-Identifier: GPL-3.0-only

//! Classification of tool risk, shell commands and SQL statements.
//!
//! The classifier is a conservative heuristic. It informs the approval policy
//! and the confirmation preview; it never grants permission by itself, and an
//! unrecognised command is treated as a mutation. Shell wrappers, command
//! substitutions and SQL `EXPLAIN`/`PRAGMA` forms are handled explicitly
//! because each can hide a write.

use termera_domain::Error;

/// Longest command or statement inspected.
pub const MAX_COMMAND_CHARS: usize = 8_192;
/// Most reasons retained for one classification.
pub const MAX_COMMAND_REASONS: usize = 8;
/// Deepest nested command substitution inspected.
pub const MAX_SUBSTITUTION_DEPTH: usize = 4;
/// Most command substitutions inspected in one command.
pub const MAX_SUBSTITUTIONS: usize = 32;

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
            push_reason(&mut bounded, reason);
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

const SUDO_VALUE_FLAGS: [&str; 13] = [
    "-u", "-g", "-p", "-C", "-h", "-r", "-t", "-T", "-U", "--user", "--group", "--prompt",
    "--chdir",
];
const ENV_VALUE_FLAGS: [&str; 4] = ["-u", "--unset", "-C", "--chdir"];
const NICE_VALUE_FLAGS: [&str; 2] = ["-n", "--adjustment"];
const STDBUF_VALUE_FLAGS: [&str; 6] = ["-i", "-o", "-e", "--input", "--output", "--error"];
const IONICE_VALUE_FLAGS: [&str; 4] = ["-c", "-n", "--class", "--classdata"];
const TASKSET_VALUE_FLAGS: [&str; 2] = ["-c", "--cpu-list"];
const TIMEOUT_VALUE_FLAGS: [&str; 4] = ["-s", "--signal", "-k", "--kill-after"];
const FLOCK_VALUE_FLAGS: [&str; 4] = ["-w", "--wait", "-E", "--conflict-exit-code"];
const WATCH_VALUE_FLAGS: [&str; 2] = ["-n", "--interval"];

/// PRAGMA names that only read state, with or without a parenthesized query
/// argument.
const READ_ONLY_PRAGMAS: [&str; 16] = [
    "table_info",
    "table_xinfo",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "foreign_key_check",
    "integrity_check",
    "quick_check",
    "database_list",
    "collation_list",
    "compile_options",
    "function_list",
    "pragma_list",
    "module_list",
    "data_version",
];

/// PRAGMA names that read state only in the bare form. An assignment or a
/// parenthesized value writes state.
const BARE_READ_PRAGMAS: [&str; 9] = [
    "foreign_keys",
    "journal_mode",
    "synchronous",
    "cache_size",
    "page_size",
    "user_version",
    "application_id",
    "encoding",
    "busy_timeout",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PragmaForm {
    Bare,
    Assignment,
    Argument,
    Other,
}

/// Classify one shell command. Unknown words and wrappers escalate.
pub fn classify_command(command: &str) -> Result<RiskAssessment, Error> {
    classify_command_at(command, 0)
}

fn classify_command_at(command: &str, depth: usize) -> Result<RiskAssessment, Error> {
    if command.trim().is_empty()
        || command.len() > MAX_COMMAND_CHARS
        || command
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
    {
        return Err(Error::InvalidInput);
    }
    if depth > MAX_SUBSTITUTION_DEPTH {
        return Ok(RiskAssessment::new(
            RiskClass::Destructive,
            vec!["nested_substitution"],
        ));
    }
    let mut risk = RiskClass::ReadOnly;
    let mut reasons: Vec<&'static str> = Vec::new();
    let extraction = extract_substitutions(command);
    if extraction.truncated {
        risk = RiskClass::Destructive;
        push_reason(&mut reasons, "unparsed_substitution");
    }
    for inner in &extraction.commands {
        // A substitution always runs a command; even a read-only inner command
        // is a mutation of the tool's claimed effect.
        risk = risk.max(RiskClass::Mutating);
        push_reason(&mut reasons, "command_substitution");
        if inner.trim().is_empty() {
            continue;
        }
        let inner = classify_command_at(inner, depth + 1)?;
        risk = risk.max(inner.risk());
        merge_reasons(&mut reasons, inner.reasons());
    }
    for segment in extraction.cleaned.split([';', '&', '|', '\n']) {
        let (segment_risk, segment_reasons) = classify_segment(segment, depth)?;
        risk = risk.max(segment_risk);
        merge_reasons(&mut reasons, &segment_reasons);
    }
    if reasons.is_empty() {
        push_reason(&mut reasons, "read_only_command");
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
        if statement.trim().is_empty() {
            continue;
        }
        let (statement_risk, statement_reasons) = classify_sql_statement(statement);
        risk = risk.max(statement_risk);
        merge_reasons(&mut reasons, &statement_reasons);
    }
    if reasons.is_empty() {
        push_reason(&mut reasons, "read_only_command");
    }
    Ok(RiskAssessment::new(risk, reasons))
}

fn classify_sql_statement(statement: &str) -> (RiskClass, Vec<&'static str>) {
    let mut risk = RiskClass::ReadOnly;
    let mut reasons: Vec<&'static str> = Vec::new();
    for content in executable_comments(statement) {
        push_reason(&mut reasons, "executable_comment");
        for part in content.split(';') {
            if part.trim().is_empty() {
                continue;
            }
            let (part_risk, part_reasons) = classify_sql_text(strip_sql_comments(part));
            risk = risk.max(part_risk);
            merge_reasons(&mut reasons, &part_reasons);
        }
    }
    let (outer_risk, outer_reasons) = classify_sql_text(strip_sql_comments(statement));
    risk = risk.max(outer_risk);
    merge_reasons(&mut reasons, &outer_reasons);
    (risk, reasons)
}

fn classify_sql_text(text: &str) -> (RiskClass, Vec<&'static str>) {
    if text.is_empty() {
        return (RiskClass::ReadOnly, Vec::new());
    }
    if let Some(rest) = strip_word_prefix(text, "explain") {
        let (analyze, explained) = parse_explain(rest);
        if explained.trim().is_empty() {
            return (RiskClass::ReadOnly, vec!["read_only_command"]);
        }
        let (inner_risk, mut reasons) = classify_sql_statement(explained);
        if analyze {
            // `EXPLAIN ANALYZE` executes the statement; a write keeps its risk.
            push_reason(&mut reasons, "explain_analyze");
            return (inner_risk, reasons);
        }
        // A plain plan does not execute the statement.
        return (
            RiskClass::ReadOnly,
            vec!["read_only_command", "explain_plan"],
        );
    }
    if let Some(rest) = strip_word_prefix(text, "pragma") {
        let (name, form) = parse_pragma(rest);
        let name = name.as_deref();
        let reads = match form {
            PragmaForm::Bare => name.is_some_and(|name| {
                READ_ONLY_PRAGMAS.contains(&name) || BARE_READ_PRAGMAS.contains(&name)
            }),
            // Only a query pragma may carry a parenthesized read argument; a
            // value pragma such as `user_version(7)` writes state.
            PragmaForm::Argument => name.is_some_and(|name| READ_ONLY_PRAGMAS.contains(&name)),
            PragmaForm::Assignment | PragmaForm::Other => false,
        };
        if reads {
            return (RiskClass::ReadOnly, vec!["read_only_command"]);
        }
        return (RiskClass::Mutating, vec!["pragma_write"]);
    }
    let Some(keyword) = first_keyword(text) else {
        return (RiskClass::ReadOnly, Vec::new());
    };
    match keyword.as_str() {
        "select" => {
            if contains_sql_keyword(text, "into") {
                // MySQL/PostgreSQL/SQL Server SELECT INTO creates a table or
                // writes OUTFILE/DUMPFILE/variables; it is not a pure read.
                (RiskClass::Mutating, vec!["select_into"])
            } else {
                (RiskClass::ReadOnly, vec!["read_only_command"])
            }
        }
        "show" | "describe" | "desc" | "values" => (RiskClass::ReadOnly, vec!["read_only_command"]),
        // A CTE can wrap a write; keep it a mutation unless the adapter proves
        // the statement read-only.
        "with" | "insert" | "update" | "delete" | "replace" | "merge" | "upsert" | "alter"
        | "comment" | "create" | "rename" => (RiskClass::Mutating, vec!["write_command"]),
        "drop" | "truncate" => (RiskClass::Destructive, vec!["delete_data"]),
        "grant" | "revoke" => (RiskClass::Destructive, vec!["privilege_change"]),
        _ => (RiskClass::Mutating, vec!["unclassified_statement"]),
    }
}

/// Split `EXPLAIN` options from the explained statement.
fn parse_explain(mut rest: &str) -> (bool, &str) {
    let mut analyze = false;
    loop {
        rest = rest.trim_start();
        if let Some(options) = rest.strip_prefix('(') {
            let Some(end) = options.find(')') else {
                return (analyze, "");
            };
            let flags = options[..end].to_ascii_lowercase();
            if flags
                .split(|character: char| !character.is_ascii_alphabetic())
                .any(|word| word == "analyze")
            {
                analyze = true;
            }
            rest = &options[end + 1..];
            break;
        }
        if let Some(after) = strip_word_prefix(rest, "analyze") {
            analyze = true;
            rest = after;
            continue;
        }
        if let Some(after) = strip_word_prefix(rest, "verbose") {
            rest = after;
            continue;
        }
        if let Some(after) = strip_word_prefix(rest, "format") {
            let after = after.trim_start();
            let after = after
                .strip_prefix('=')
                .map_or(after, |value| value.trim_start());
            let width = after
                .chars()
                .take_while(|character| character.is_ascii_alphanumeric())
                .count();
            rest = if width > 0 { &after[width..] } else { after };
            continue;
        }
        break;
    }
    (analyze, rest.trim_start())
}

/// The pragma name and whether it assigns a value.
fn parse_pragma(rest: &str) -> (Option<String>, PragmaForm) {
    let trimmed = rest.trim_start();
    let name: String = trimmed
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
        .collect();
    let after = trimmed[name.len()..].trim_start();
    let form = if after.is_empty() {
        PragmaForm::Bare
    } else if after.starts_with('=') {
        PragmaForm::Assignment
    } else if let Some(arguments) = after.strip_prefix('(') {
        if arguments.contains(')') {
            PragmaForm::Argument
        } else {
            PragmaForm::Other
        }
    } else {
        PragmaForm::Other
    };
    let name = if name.is_empty() {
        None
    } else {
        Some(name.to_ascii_lowercase())
    };
    (name, form)
}

fn classify_segment(segment: &str, depth: usize) -> Result<(RiskClass, Vec<&'static str>), Error> {
    let Some(tokens) = tokenize(segment) else {
        return Ok((RiskClass::Mutating, vec!["unparsed_command"]));
    };
    if tokens.is_empty() {
        return Ok((RiskClass::ReadOnly, Vec::new()));
    }
    let mut risk = RiskClass::ReadOnly;
    let mut reasons: Vec<&'static str> = Vec::new();
    let mut index = 0_usize;
    let mut assignments = 0_usize;
    while index < tokens.len() && is_assignment(&tokens[index]) {
        assignments += 1;
        index += 1;
    }
    if index >= tokens.len() {
        if assignments > 0 {
            return Ok((RiskClass::Mutating, vec!["shell_state_change"]));
        }
        return Ok((RiskClass::ReadOnly, Vec::new()));
    }
    loop {
        let Some(word) = tokens.get(index) else {
            return Ok((risk, reasons));
        };
        let name = basename(word).to_ascii_lowercase();
        match name.as_str() {
            "sudo" | "doas" => {
                risk = RiskClass::Destructive;
                push_reason(&mut reasons, "privilege_escalation");
                index += 1;
                index = skip_options_with_values(&tokens, index, &SUDO_VALUE_FLAGS);
            }
            "su" | "runuser" => {
                risk = RiskClass::Destructive;
                push_reason(&mut reasons, "privilege_escalation");
                return Ok((risk, reasons));
            }
            "env" => {
                index += 1;
                'env_options: while index < tokens.len() {
                    let token = &tokens[index];
                    if token == "--" {
                        index += 1;
                        break;
                    }
                    if token.starts_with("--") {
                        let long = &token[2..];
                        let (name, inline) = long
                            .split_once('=')
                            .map_or((long, None), |(name, value)| (name, Some(value)));
                        // GNU getopt accepts any unambiguous prefix of a long
                        // option, so --s, --split and --split-str all select
                        // --split-string.
                        if !name.is_empty() && "split-string".starts_with(name) {
                            if let Some(value) = inline {
                                let command = split_string_command(&tokens, value, index + 1);
                                apply_split_string(&command, depth, &mut risk, &mut reasons)?;
                            } else {
                                let Some(value) = tokens.get(index + 1) else {
                                    risk = risk.max(RiskClass::Destructive);
                                    push_reason(&mut reasons, "unparsed_split_string");
                                    index = tokens.len();
                                    break;
                                };
                                let command = split_string_command(&tokens, value, index + 2);
                                apply_split_string(&command, depth, &mut risk, &mut reasons)?;
                            }
                            index = tokens.len();
                            break;
                        }
                        let next = skip_options_with_values(&tokens, index, &ENV_VALUE_FLAGS);
                        index = if next > index { next } else { index + 1 };
                        continue;
                    }
                    if token != "-" && token.starts_with('-') {
                        let body = &token[1..];
                        let mut extra = 0_usize;
                        let mut split = false;
                        for (offset, flag) in body.char_indices() {
                            match flag {
                                // -u and -C take the rest of the cluster, or the
                                // next argument. In -uSOMETHING the S is the
                                // option's value, not a split-string.
                                'u' | 'C' => {
                                    if body[offset + 1..].is_empty() {
                                        if index + 1 >= tokens.len() {
                                            risk = risk.max(RiskClass::Mutating);
                                            push_reason(&mut reasons, "unparsed_option");
                                            index = tokens.len();
                                            break 'env_options;
                                        }
                                        extra = 1;
                                    }
                                    break;
                                }
                                'S' => {
                                    let value = &body[offset + 1..];
                                    if value.is_empty() {
                                        let Some(value) = tokens.get(index + 1) else {
                                            risk = risk.max(RiskClass::Destructive);
                                            push_reason(&mut reasons, "unparsed_split_string");
                                            index = tokens.len();
                                            break 'env_options;
                                        };
                                        let command =
                                            split_string_command(&tokens, value, index + 2);
                                        apply_split_string(
                                            &command,
                                            depth,
                                            &mut risk,
                                            &mut reasons,
                                        )?;
                                    } else {
                                        let command =
                                            split_string_command(&tokens, value, index + 1);
                                        apply_split_string(
                                            &command,
                                            depth,
                                            &mut risk,
                                            &mut reasons,
                                        )?;
                                    }
                                    split = true;
                                    break;
                                }
                                _ => {}
                            }
                        }
                        if split {
                            index = tokens.len();
                            break;
                        }
                        index += 1 + extra;
                        continue;
                    }
                    break;
                }
                let mut assignments = 0_usize;
                while index < tokens.len() && is_assignment(&tokens[index]) {
                    assignments += 1;
                    index += 1;
                }
                if assignments > 0 && index >= tokens.len() {
                    risk = risk.max(RiskClass::Mutating);
                    push_reason(&mut reasons, "shell_state_change");
                }
            }
            "nice" => {
                index += 1;
                index = skip_options_with_values(&tokens, index, &NICE_VALUE_FLAGS);
            }
            "nohup" | "command" | "builtin" | "time" => {
                index += 1;
                index = skip_options(&tokens, index);
            }
            "stdbuf" => {
                index += 1;
                index = skip_options_with_values(&tokens, index, &STDBUF_VALUE_FLAGS);
            }
            "setsid" => {
                index += 1;
                index = skip_options(&tokens, index);
            }
            "ionice" => {
                index += 1;
                index = skip_options_with_values(&tokens, index, &IONICE_VALUE_FLAGS);
            }
            "taskset" => {
                index += 1;
                index = skip_options_with_values(&tokens, index, &TASKSET_VALUE_FLAGS);
            }
            "chrt" => {
                index += 1;
                index = skip_options(&tokens, index);
                if index < tokens.len() && !tokens[index].starts_with('-') {
                    index += 1;
                }
            }
            "timeout" => {
                index += 1;
                index = skip_options_with_values(&tokens, index, &TIMEOUT_VALUE_FLAGS);
                if index < tokens.len() {
                    index += 1;
                }
            }
            "flock" => {
                index += 1;
                if tokens
                    .get(index)
                    .is_some_and(|token| token == "-c" || token == "--command")
                {
                    risk = RiskClass::Destructive;
                    push_reason(&mut reasons, "arbitrary_code");
                    return Ok((risk, reasons));
                }
                index = skip_options_with_values(&tokens, index, &FLOCK_VALUE_FLAGS);
                if index < tokens.len() {
                    index += 1;
                }
            }
            "watch" => {
                risk = risk.max(RiskClass::Mutating);
                push_reason(&mut reasons, "repeated_execution");
                index += 1;
                index = skip_options_with_values(&tokens, index, &WATCH_VALUE_FLAGS);
            }
            "xargs" => {
                risk = RiskClass::Destructive;
                push_reason(&mut reasons, "arbitrary_code");
                return Ok((risk, reasons));
            }
            "busybox" => {
                index += 1;
            }
            _ => break,
        }
    }
    let Some(executable) = tokens.get(index) else {
        return Ok((risk, reasons));
    };
    let executable = basename(executable).to_ascii_lowercase();
    let arguments = &tokens[index + 1..];
    if tokens.iter().any(|token| token.contains('>')) {
        risk = risk.max(RiskClass::Mutating);
        push_reason(&mut reasons, "redirection");
    }
    match executable.as_str() {
        "find" => {
            if arguments.iter().any(|argument| argument == "-delete") {
                risk = RiskClass::Destructive;
                push_reason(&mut reasons, "delete_data");
            } else if arguments.iter().any(|argument| {
                matches!(argument.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
            }) {
                risk = RiskClass::Destructive;
                push_reason(&mut reasons, "arbitrary_code");
            } else {
                push_reason(&mut reasons, "read_only_command");
            }
        }
        "sed" => {
            if arguments
                .iter()
                .any(|argument| argument.starts_with("-i") || argument == "--in-place")
            {
                risk = risk.max(RiskClass::Mutating);
                push_reason(&mut reasons, "write_command");
            } else {
                push_reason(&mut reasons, "read_only_command");
            }
        }
        "git" => {
            let positional = first_positional(arguments, &["-C", "--git-dir", "--work-tree", "-c"]);
            git_risk(positional, &mut risk, &mut reasons);
        }
        "docker" | "podman" | "nerdctl" => {
            let positional = first_positional(
                arguments,
                &[
                    "--context",
                    "-H",
                    "--host",
                    "--config",
                    "-c",
                    "--log-level",
                    "-l",
                ],
            );
            container_risk(positional, &mut risk, &mut reasons);
        }
        "kubectl" => {
            let positional = first_positional(
                arguments,
                &[
                    "-n",
                    "--namespace",
                    "--context",
                    "--kubeconfig",
                    "--cluster",
                    "--user",
                    "-s",
                    "--server",
                ],
            );
            kubectl_risk(positional, &mut risk, &mut reasons);
        }
        "systemctl" => {
            let read_only = arguments.first().is_some_and(|subcommand| {
                matches!(
                    subcommand.as_str(),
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
                push_reason(&mut reasons, "read_only_command");
            } else {
                risk = RiskClass::Destructive;
                push_reason(&mut reasons, "service_state_change");
            }
        }
        "curl" | "wget" => {
            let writes = arguments.iter().any(|argument| {
                matches!(
                    argument.as_str(),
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
                push_reason(&mut reasons, "network_write");
            } else {
                push_reason(&mut reasons, "read_only_command");
            }
        }
        "ssh" | "scp" | "sftp" | "rsync" => {
            risk = risk.max(RiskClass::Mutating);
            push_reason(&mut reasons, "remote_command");
        }
        "bash" | "sh" | "dash" | "ksh" | "zsh" | "fish" | "pwsh" | "powershell" | "python"
        | "python3" | "node" | "perl" | "ruby" | "eval" | "exec" => {
            risk = RiskClass::Destructive;
            push_reason(&mut reasons, "arbitrary_code");
        }
        _ if DESTRUCTIVE_COMMANDS.contains(&executable.as_str()) => {
            risk = RiskClass::Destructive;
            push_reason(&mut reasons, "delete_data");
        }
        _ if READ_ONLY_COMMANDS.contains(&executable.as_str()) => {
            push_reason(&mut reasons, "read_only_command");
        }
        _ if READ_ONLY_NETWORK.contains(&executable.as_str()) => {
            push_reason(&mut reasons, "read_only_command");
        }
        _ => {
            risk = risk.max(RiskClass::Mutating);
            push_reason(&mut reasons, "unclassified_command");
        }
    }
    Ok((risk, reasons))
}

fn git_risk(arguments: &[String], risk: &mut RiskClass, reasons: &mut Vec<&'static str>) {
    let Some(subcommand) = arguments.first().map(String::as_str) else {
        push_reason(reasons, "read_only_command");
        return;
    };
    let flags = &arguments[1..];
    match subcommand {
        "status" | "log" | "diff" | "show" | "blame" | "grep" | "rev-parse" | "ls-files"
        | "describe" => push_reason(reasons, "read_only_command"),
        "push" => {
            if flags
                .iter()
                .any(|flag| matches!(flag.as_str(), "--force" | "-f" | "--force-with-lease"))
            {
                *risk = RiskClass::Destructive;
                push_reason(reasons, "remote_history_change");
            } else {
                *risk = RiskClass::Mutating;
                push_reason(reasons, "remote_write");
            }
        }
        "reset" => {
            if flags.iter().any(|flag| flag == "--hard") {
                *risk = RiskClass::Destructive;
                push_reason(reasons, "discard_changes");
            } else {
                *risk = RiskClass::Mutating;
                push_reason(reasons, "write_command");
            }
        }
        "clean" => {
            *risk = RiskClass::Destructive;
            push_reason(reasons, "delete_data");
        }
        _ => {
            *risk = RiskClass::Mutating;
            push_reason(reasons, "write_command");
        }
    }
}

fn container_risk(arguments: &[String], risk: &mut RiskClass, reasons: &mut Vec<&'static str>) {
    let Some(subcommand) = arguments.first().map(String::as_str) else {
        *risk = RiskClass::Mutating;
        push_reason(reasons, "unclassified_command");
        return;
    };
    match subcommand {
        "ps" | "images" | "logs" | "inspect" | "version" | "info" | "stats" | "top" | "port"
        | "history" | "diff" => push_reason(reasons, "read_only_command"),
        "rm" | "rmi" | "kill" | "prune" | "system" => {
            *risk = RiskClass::Destructive;
            push_reason(reasons, "delete_data");
        }
        "stop" | "restart" | "pause" | "unpause" | "run" | "create" | "build" | "pull" | "push" => {
            *risk = RiskClass::Mutating;
            push_reason(reasons, "service_state_change");
        }
        _ => {
            *risk = RiskClass::Mutating;
            push_reason(reasons, "unclassified_command");
        }
    }
}

fn kubectl_risk(arguments: &[String], risk: &mut RiskClass, reasons: &mut Vec<&'static str>) {
    let Some(subcommand) = arguments.first().map(String::as_str) else {
        *risk = RiskClass::Mutating;
        push_reason(reasons, "unclassified_command");
        return;
    };
    match subcommand {
        "get" | "describe" | "logs" | "version" | "explain" | "top" => {
            push_reason(reasons, "read_only_command");
        }
        "delete" | "drain" | "cordon" | "uncordon" | "exec" | "run" | "cp" => {
            *risk = RiskClass::Destructive;
            push_reason(reasons, "delete_data");
        }
        "apply" | "patch" | "replace" | "edit" | "scale" | "rollout" | "label" | "annotate"
        | "taint" | "set" => {
            *risk = RiskClass::Mutating;
            push_reason(reasons, "write_command");
        }
        "config" | "auth" | "api-resources" | "api-versions" | "events" | "cluster-info" => {
            push_reason(reasons, "read_only_command");
        }
        _ => {
            *risk = RiskClass::Mutating;
            push_reason(reasons, "unclassified_command");
        }
    }
}

fn push_reason(reasons: &mut Vec<&'static str>, reason: &'static str) {
    if reasons.len() < MAX_COMMAND_REASONS && !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn merge_reasons(reasons: &mut Vec<&'static str>, source: &[&'static str]) {
    for reason in source {
        push_reason(reasons, reason);
    }
}

/// Split one segment into unquoted tokens. Unbalanced quotes are refused.
fn tokenize(segment: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut single = false;
    let mut double = false;
    let mut escaped = false;
    for character in segment.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        match character {
            '\\' if !single => escaped = true,
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            character if character.is_whitespace() && !single && !double => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            character => current.push(character),
        }
    }
    if single || double || escaped {
        return None;
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Some(tokens)
}

fn skip_options(tokens: &[String], mut index: usize) -> usize {
    while index < tokens.len() && tokens[index].starts_with('-') && tokens[index] != "-" {
        index += 1;
    }
    index
}

fn split_string_command(tokens: &[String], value: &str, rest: usize) -> String {
    let mut command = value.to_owned();
    for token in &tokens[rest..] {
        command.push(' ');
        command.push_str(token);
    }
    command
}

fn apply_split_string(
    value: &str,
    depth: usize,
    risk: &mut RiskClass,
    reasons: &mut Vec<&'static str>,
) -> Result<(), Error> {
    push_reason(reasons, "split_string");
    if value.trim().is_empty() {
        *risk = (*risk).max(RiskClass::Mutating);
        return Ok(());
    }
    let inner = classify_command_at(value, depth.saturating_add(1))?;
    *risk = (*risk).max(inner.risk());
    merge_reasons(reasons, inner.reasons());
    Ok(())
}

fn skip_options_with_values(tokens: &[String], mut index: usize, flags: &[&str]) -> usize {
    while index < tokens.len() && tokens[index].starts_with('-') && tokens[index] != "-" {
        let token = &tokens[index];
        let mut follows = false;
        let mut inline = false;
        for flag in flags {
            if token == flag {
                follows = true;
                break;
            }
            if flag.starts_with("--") {
                if token.len() > flag.len()
                    && token.starts_with(flag)
                    && token.as_bytes().get(flag.len()) == Some(&b'=')
                {
                    inline = true;
                    break;
                }
            } else if flag.len() == 2 && token.len() > 2 && token.starts_with(flag) {
                inline = true;
                break;
            }
        }
        index += 1;
        if follows && !inline && index < tokens.len() {
            index += 1;
        }
    }
    index
}

/// The arguments from the first positional word, after global options.
fn first_positional<'a>(tokens: &'a [String], value_flags: &[&str]) -> &'a [String] {
    let mut index = 0_usize;
    while index < tokens.len() && tokens[index].starts_with('-') && tokens[index] != "-" {
        let token = &tokens[index];
        let follows = value_flags.iter().any(|flag| token == flag)
            || value_flags.iter().any(|flag| {
                token.starts_with("--") && token.starts_with(flag) && token.contains('=')
            });
        index += 1;
        if follows && index < tokens.len() {
            index += 1;
        }
    }
    &tokens[index..]
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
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

#[derive(Debug, Default)]
struct Extraction {
    cleaned: String,
    commands: Vec<String>,
    truncated: bool,
}

/// Remove `$(...)`, `<(...)` and backtick substitutions, keeping their inner
/// commands for a recursive classification.
fn extract_substitutions(command: &str) -> Extraction {
    let characters: Vec<char> = command.chars().collect();
    let mut extraction = Extraction::default();
    let mut index = 0_usize;
    let mut single = false;
    while index < characters.len() {
        let character = characters[index];
        if character == '\\' && !single {
            extraction.cleaned.push(character);
            if let Some(next) = characters.get(index + 1) {
                extraction.cleaned.push(*next);
            }
            index += 2;
            continue;
        }
        if character == '\'' {
            single = !single;
            extraction.cleaned.push(character);
            index += 1;
            continue;
        }
        if single {
            extraction.cleaned.push(character);
            index += 1;
            continue;
        }
        if character == '`' {
            let mut end = index + 1;
            while end < characters.len() && characters[end] != '`' {
                if characters[end] == '\\' {
                    end += 1;
                }
                end += 1;
            }
            if end >= characters.len() || extraction.commands.len() >= MAX_SUBSTITUTIONS {
                extraction.truncated = true;
                break;
            }
            extraction
                .commands
                .push(characters[index + 1..end].iter().collect());
            extraction.cleaned.push(' ');
            index = end + 1;
            continue;
        }
        if (character == '$' || character == '<') && characters.get(index + 1) == Some(&'(') {
            let Some((inner, end)) = balanced(&characters, index + 1) else {
                extraction.truncated = true;
                break;
            };
            if extraction.commands.len() >= MAX_SUBSTITUTIONS {
                extraction.truncated = true;
                break;
            }
            extraction.commands.push(inner);
            extraction.cleaned.push(' ');
            index = end + 1;
            continue;
        }
        extraction.cleaned.push(character);
        index += 1;
    }
    extraction
}

/// Extract the contents of a parenthesized command substitution.
fn balanced(characters: &[char], open: usize) -> Option<(String, usize)> {
    let mut depth = 0_usize;
    let mut index = open;
    let mut escaped = false;
    while index < characters.len() {
        let character = characters[index];
        if escaped {
            escaped = false;
            index += 1;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let inner: String = characters[open + 1..index].iter().collect();
                    return Some((inner, index));
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn strip_sql_comments(statement: &str) -> &str {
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
            return text;
        }
    }
}

/// Whether one SQL word appears outside quoted strings and identifiers.
fn contains_sql_keyword(text: &str, keyword: &str) -> bool {
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in text.chars() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == active {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"' | '`') {
            if word.eq_ignore_ascii_case(keyword) {
                return true;
            }
            word.clear();
            quote = Some(character);
        } else if character.is_ascii_alphanumeric() || character == '_' {
            word.push(character);
        } else {
            if word.eq_ignore_ascii_case(keyword) {
                return true;
            }
            word.clear();
        }
    }
    word.eq_ignore_ascii_case(keyword)
}

/// MySQL and MariaDB execute `/*! ... */` and `/*M! ... */` comments.
fn executable_comments(statement: &str) -> Vec<String> {
    let bytes = statement.as_bytes();
    let mut comments = Vec::new();
    let mut index = 0_usize;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' {
                index = index.saturating_add(2);
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' | b'`' => {
                quote = Some(byte);
                index += 1;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let content_start = index + 2;
                if let Some(close) = statement[content_start..].find("*/") {
                    let content_end = content_start + close;
                    if let Some(content) =
                        executable_content(&statement[content_start..content_end])
                    {
                        comments.push(content);
                    }
                    index = content_end + 2;
                } else {
                    if let Some(content) = executable_content(&statement[content_start..]) {
                        comments.push(content);
                    }
                    break;
                }
            }
            _ => index += 1,
        }
    }
    comments
}

fn executable_content(interior: &str) -> Option<String> {
    let content = interior
        .strip_prefix('!')
        .or_else(|| interior.strip_prefix("M!"))?;
    let content = content.trim_start();
    let content = content
        .trim_start_matches(|character: char| character.is_ascii_digit())
        .trim_start();
    if content.is_empty() {
        None
    } else {
        Some(content.to_owned())
    }
}

fn strip_word_prefix<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let text = text.trim_start();
    if text.len() < word.len()
        || !text.is_char_boundary(word.len())
        || !text[..word.len()].eq_ignore_ascii_case(word)
    {
        return None;
    }
    let rest = &text[word.len()..];
    let boundary = rest
        .chars()
        .next()
        .is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_');
    boundary.then(|| rest.trim_start())
}

fn first_keyword(statement: &str) -> Option<String> {
    let text = strip_sql_comments(statement);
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

    fn sql_risk(statement: &str) -> RiskClass {
        classify_sql(statement).unwrap().risk()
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
        assert_eq!(risk("FOO=1 ls"), RiskClass::ReadOnly);
        assert_eq!(risk("env FOO=1 ls"), RiskClass::ReadOnly);
        assert_eq!(risk("nice -n 5 ls"), RiskClass::ReadOnly);
        assert_eq!(risk("timeout 5 ls"), RiskClass::ReadOnly);
        assert_eq!(risk("command -v ls"), RiskClass::ReadOnly);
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
    fn wrappers_cannot_hide_a_destructive_command() {
        assert_eq!(risk("env rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("env FOO=1 rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("nice rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("nohup rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("timeout 5 rm -rf /"), RiskClass::Destructive);
        assert_eq!(
            risk("sudo -u root env FOO=1 rm -rf /"),
            RiskClass::Destructive
        );
        assert_eq!(risk("busybox rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("flock /tmp/lock rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("watch rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("xargs rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("sh -c 'rm -rf /'"), RiskClass::Destructive);
    }

    #[test]
    fn split_strings_are_classified_as_commands() {
        assert_eq!(risk("env -S 'rm -rf /'"), RiskClass::Destructive);
        assert_eq!(risk("env --s='rm -rf /'"), RiskClass::Destructive);
        assert_eq!(risk("env --split='rm -rf /'"), RiskClass::Destructive);
        assert_eq!(risk("env --split-str='rm -rf /'"), RiskClass::Destructive);
        assert_eq!(risk("env --split-str 'rm -rf /'"), RiskClass::Destructive);
        assert_eq!(risk("env -uSOMETHING rm -rf /"), RiskClass::Destructive);
        assert_eq!(risk("env -uSOMETHING"), RiskClass::ReadOnly);
        assert_eq!(
            risk("env --split-string 'rm -rf /'"),
            RiskClass::Destructive
        );
        assert_eq!(
            risk("env --split-string='rm -rf /'"),
            RiskClass::Destructive
        );
        assert_eq!(risk("env -S\"rm -rf /\""), RiskClass::Destructive);
        assert_eq!(risk("env -S 'echo $(rm -rf /)'"), RiskClass::Destructive);
        assert_eq!(risk("env -S 'sh -c \"rm -rf /\"'"), RiskClass::Destructive);
        assert_eq!(risk("env -S 'echo hi'"), RiskClass::ReadOnly);
        assert_eq!(
            risk("env -S 'echo hi' rm -rf /"),
            RiskClass::ReadOnly,
            "remaining argv is appended to the split command"
        );
        assert_eq!(risk("env -S 'rm' -rf /"), RiskClass::Destructive);
        assert_eq!(risk("env -S 'ls' -la"), RiskClass::ReadOnly);
        assert_eq!(risk("env -iS 'rm -rf /'"), RiskClass::Destructive);
    }

    #[test]
    fn command_substitution_cannot_hide_a_destructive_command() {
        assert_eq!(risk("echo $(rm -rf /)"), RiskClass::Destructive);
        assert_eq!(risk("echo \"$(rm -rf /)\""), RiskClass::Destructive);
        assert_eq!(risk("echo `rm -rf /`"), RiskClass::Destructive);
        assert_eq!(risk("echo <(rm -rf /)"), RiskClass::Destructive);
        assert_eq!(risk("echo $(cat /etc/hostname)"), RiskClass::Mutating);
        assert_eq!(risk("echo $(rm -rf /"), RiskClass::Destructive);
        assert_eq!(
            risk("echo '$(rm -rf /)'"),
            RiskClass::ReadOnly,
            "single quotes disable substitution"
        );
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
        assert_eq!(sql_risk("SELECT * FROM users"), RiskClass::ReadOnly);
        assert_eq!(
            sql_risk("-- comment\nSELECT 1; DROP TABLE users"),
            RiskClass::Destructive
        );
        assert_eq!(
            sql_risk("INSERT INTO users VALUES (1)"),
            RiskClass::Mutating
        );
        assert_eq!(sql_risk("TRUNCATE users"), RiskClass::Destructive);
        assert_eq!(sql_risk("EXPLAIN SELECT 1"), RiskClass::ReadOnly);
        assert_eq!(
            sql_risk("WITH x AS (SELECT 1) SELECT * FROM x"),
            RiskClass::Mutating
        );
    }

    #[test]
    fn explain_analyze_executes_the_explained_statement() {
        assert_eq!(sql_risk("EXPLAIN SELECT 1"), RiskClass::ReadOnly);
        assert_eq!(
            sql_risk("EXPLAIN ANALYZE DELETE FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(
            sql_risk("EXPLAIN (ANALYZE, BUFFERS) DELETE FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(
            sql_risk("EXPLAIN ANALYZE DROP TABLE users"),
            RiskClass::Destructive
        );
        assert_eq!(sql_risk("EXPLAIN (VERBOSE) SELECT 1"), RiskClass::ReadOnly);
    }

    #[test]
    fn pragma_reads_and_writes_are_distinguished() {
        assert_eq!(sql_risk("PRAGMA table_info(users)"), RiskClass::ReadOnly);
        assert_eq!(sql_risk("PRAGMA foreign_keys"), RiskClass::ReadOnly);
        assert_eq!(sql_risk("PRAGMA journal_mode=DELETE"), RiskClass::Mutating);
        assert_eq!(sql_risk("PRAGMA journal_mode(DELETE)"), RiskClass::Mutating);
        assert_eq!(sql_risk("PRAGMA journal_mode"), RiskClass::ReadOnly);
        assert_eq!(sql_risk("PRAGMA writable_schema=ON"), RiskClass::Mutating);
        assert_eq!(sql_risk("PRAGMA user_version = 7"), RiskClass::Mutating);
        assert_eq!(sql_risk("PRAGMA user_version(7)"), RiskClass::Mutating);
        assert_eq!(sql_risk("PRAGMA user_version"), RiskClass::ReadOnly);
        assert_eq!(sql_risk("PRAGMA integrity_check(1)"), RiskClass::ReadOnly);
        assert_eq!(sql_risk("PRAGMA optimize"), RiskClass::Mutating);
    }

    #[test]
    fn select_into_forms_are_writes() {
        assert_eq!(
            sql_risk("SELECT * INTO new_table FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(
            sql_risk("SELECT * INTO OUTFILE '/tmp/users.csv' FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(
            sql_risk("SELECT * INTO @saved FROM users"),
            RiskClass::Mutating
        );
        assert_eq!(sql_risk("SELECT 'into' FROM users"), RiskClass::ReadOnly);
        assert_eq!(
            sql_risk("SELECT * FROM users WHERE note = 'into'"),
            RiskClass::ReadOnly
        );
        assert_eq!(
            sql_risk("SELECT into_table FROM users"),
            RiskClass::ReadOnly
        );
    }

    #[test]
    fn executable_comments_are_classified() {
        assert_eq!(
            sql_risk("/*!50000 DROP TABLE users */"),
            RiskClass::Destructive
        );
        assert_eq!(
            sql_risk("/*!50000 INSERT INTO users VALUES (1) */"),
            RiskClass::Mutating
        );
        assert_eq!(sql_risk("/*!40101 SET @OLD = 1 */"), RiskClass::Mutating);
        assert_eq!(
            sql_risk("SELECT 1 /*!50000 DROP TABLE users */"),
            RiskClass::Destructive
        );
        assert_eq!(
            sql_risk("/*M!100100 DROP TABLE users */"),
            RiskClass::Destructive
        );
        assert_eq!(
            sql_risk("/*!50000 DROP TABLE users"),
            RiskClass::Destructive
        );
        assert_eq!(
            sql_risk("SELECT '/*!50000 DROP TABLE users */'"),
            RiskClass::ReadOnly
        );
        assert_eq!(sql_risk("/* DROP TABLE users */"), RiskClass::ReadOnly);
        assert_eq!(sql_risk("/*!50000 SELECT 1 */"), RiskClass::ReadOnly);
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
