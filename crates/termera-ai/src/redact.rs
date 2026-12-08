// SPDX-License-Identifier: GPL-3.0-only

//! Detection and redaction of credentials in text and JSON.
//!
//! The rules are deliberately conservative: a value is replaced whenever a
//! known credential form is visible. Redaction is the last line of defence for
//! audit details, plan previews and tool output, not a parser for arbitrary
//! data formats. Model-context attachments use [`detect_secrets`] to refuse a
//! secret instead of silently changing it.

use std::collections::BTreeSet;

use serde_json::Value;

/// The credential form that was found in a text.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SecretKind {
    PrivateKey,
    Authorization,
    ApiKey,
    Password,
    Token,
    UrlCredentials,
}

impl SecretKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::PrivateKey => "private_key",
            Self::Authorization => "authorization",
            Self::ApiKey => "api_key",
            Self::Password => "password",
            Self::Token => "token",
            Self::UrlCredentials => "url_credentials",
        }
    }
}

/// Credential-shaped word prefixes.
const TOKEN_PREFIXES: [&str; 16] = [
    "sk-",
    "sk_",
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "glpat-",
    "akia",
    "asia",
    "aiza",
    "ya29.",
];

/// Return the distinct credential forms visible in `text`.
pub fn detect_secrets(text: &str) -> Vec<SecretKind> {
    let mut found = BTreeSet::new();
    let mut in_key_block = false;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if in_key_block {
            found.insert(SecretKind::PrivateKey);
            if is_key_block_end(&lower) {
                in_key_block = false;
            }
            continue;
        }
        if is_key_block_start(&lower) {
            found.insert(SecretKind::PrivateKey);
            in_key_block = true;
            continue;
        }
        if lower.contains("authorization:") {
            found.insert(SecretKind::Authorization);
        }
        if let Some(kind) = assignment_secret(line) {
            found.insert(kind);
        }
        if has_url_credentials(line) {
            found.insert(SecretKind::UrlCredentials);
        }
        if credential_tokens(line) {
            found.insert(SecretKind::Token);
        }
    }
    found.into_iter().collect()
}

/// Whether `text` contains any credential form.
pub fn contains_secret(text: &str) -> bool {
    !detect_secrets(text).is_empty()
}

/// Replace every visible credential form in `text`.
pub fn redact_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut in_key_block = false;
    for line in text.split_inclusive('\n') {
        let (body, ending) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        let lower = body.to_ascii_lowercase();
        if in_key_block {
            if is_key_block_end(&lower) {
                in_key_block = false;
            }
            continue;
        }
        if is_key_block_start(&lower) {
            output.push_str("<redacted private key block>");
            output.push_str(ending);
            in_key_block = true;
            continue;
        }
        output.push_str(&redact_line(body));
        output.push_str(ending);
    }
    output
}

/// Redact credential-shaped values in every string of `value`.
pub fn redact_json(value: &mut Value) {
    match value {
        Value::Object(entries) => {
            for (key, entry) in entries.iter_mut() {
                if sensitive_key(key).is_some() && !entry.is_null() {
                    *entry = Value::String("<redacted>".to_owned());
                } else {
                    redact_json(entry);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json(item);
            }
        }
        Value::String(text) => {
            let redacted = redact_text(text);
            if redacted != *text {
                *text = redacted;
            }
        }
        _ => {}
    }
}

fn redact_line(line: &str) -> String {
    if line.is_empty() {
        return String::new();
    }
    let lower = line.to_ascii_lowercase();
    if let Some(index) = lower.find("authorization:") {
        let value_start = index + "authorization:".len();
        let mut output = String::with_capacity(value_start + 16);
        output.push_str(&line[..value_start]);
        output.push_str(" <redacted>");
        return output;
    }
    let output = redact_url_credentials(line);
    let output = redact_bearer(&output);
    let output = redact_assignment(&output).unwrap_or(output);
    redact_credential_tokens(&output)
}

fn is_key_block_start(lower: &str) -> bool {
    lower.contains("-----begin ") && lower.contains("private key")
}

fn is_key_block_end(lower: &str) -> bool {
    lower.contains("-----end ") && lower.contains("private key")
}

/// The key that precedes the first `=` or `:` in a line, without prefixes.
fn assignment_key(line: &str) -> Option<(&str, usize)> {
    let position = line.find(['=', ':'])?;
    let key = line[..position]
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_start_matches('-');
    Some((key, position))
}

fn assignment_secret(line: &str) -> Option<SecretKind> {
    let (key, position) = assignment_key(line)?;
    let kind = sensitive_key(key)?;
    let value = line[position + 1..].trim();
    if is_placeholder(value) {
        return None;
    }
    Some(kind)
}

fn redact_assignment(line: &str) -> Option<String> {
    let (key, position) = assignment_key(line)?;
    sensitive_key(key)?;
    let value = line[position + 1..].trim();
    if is_placeholder(value) {
        return None;
    }
    let mut output = String::with_capacity(position + 16);
    output.push_str(&line[..position]);
    output.push_str(&line[position..=position]);
    if line[position + 1..].starts_with(' ') {
        output.push(' ');
    }
    output.push_str("<redacted>");
    Some(output)
}

fn redact_bearer(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let mut output = String::with_capacity(line.len());
    let mut cursor = 0_usize;
    while let Some(found) = lower[cursor..].find("bearer ") {
        let start = cursor + found;
        let value_start = start + "bearer ".len();
        output.push_str(&line[cursor..value_start]);
        let value_end = line[value_start..]
            .find(is_value_delimiter)
            .map_or(line.len(), |offset| value_start + offset);
        output.push_str("<redacted>");
        cursor = value_end;
    }
    output.push_str(&line[cursor..]);
    output
}

fn redact_url_credentials(line: &str) -> String {
    let Some(scheme_end) = line.find("://") else {
        return line.to_owned();
    };
    let authority_start = scheme_end + 3;
    let authority_len = line[authority_start..]
        .find(is_value_delimiter)
        .unwrap_or(line.len() - authority_start);
    let authority = &line[authority_start..authority_start + authority_len];
    let Some(at) = authority.rfind('@') else {
        return line.to_owned();
    };
    if !authority[..at].contains(':') {
        return line.to_owned();
    }
    let mut output = String::with_capacity(line.len());
    output.push_str(&line[..authority_start]);
    output.push_str("<redacted>");
    output.push_str(&line[authority_start + at..]);
    output
}

fn has_url_credentials(line: &str) -> bool {
    redact_url_credentials(line) != line
}

fn redact_credential_tokens(line: &str) -> String {
    let mut output = String::with_capacity(line.len());
    let mut start = 0_usize;
    for (index, character) in line.char_indices() {
        if !is_token_char(character) {
            push_token(&mut output, &line[start..index]);
            output.push(character);
            start = index + character.len_utf8();
        }
    }
    push_token(&mut output, &line[start..]);
    output
}

fn push_token(output: &mut String, token: &str) {
    if is_credential_token(token) {
        output.push_str("<redacted>");
    } else {
        output.push_str(token);
    }
}

fn credential_tokens(line: &str) -> bool {
    line.split(|character: char| !is_token_char(character))
        .any(is_credential_token)
}

fn is_token_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '+')
}

fn is_credential_token(token: &str) -> bool {
    if token.len() < 16 {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    if TOKEN_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }
    token.starts_with("eyJ") && token.matches('.').count() == 2
}

fn is_value_delimiter(character: char) -> bool {
    character.is_whitespace() || matches!(character, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
}

fn sensitive_key(key: &str) -> Option<SecretKind> {
    let normalized: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_lowercase())
        .collect();
    if normalized.is_empty() || normalized.len() > 64 {
        return None;
    }
    if normalized == "authorization" || normalized == "proxyauthorization" {
        return Some(SecretKind::Authorization);
    }
    if normalized.contains("privatekey") {
        return Some(SecretKind::PrivateKey);
    }
    if normalized.contains("password")
        || normalized.ends_with("passwd")
        || normalized.ends_with("pwd")
    {
        return Some(SecretKind::Password);
    }
    if normalized.contains("apikey") {
        return Some(SecretKind::ApiKey);
    }
    if normalized == "token"
        || normalized.ends_with("token")
        || normalized.ends_with("secret")
        || normalized.contains("credential")
        || normalized.ends_with("accesskey")
        || normalized.ends_with("secretkey")
    {
        return Some(SecretKind::Token);
    }
    None
}

fn is_placeholder(value: &str) -> bool {
    let value = value.trim().trim_matches('"').trim_matches('\'');
    if value.is_empty() {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "null" | "none" | "true" | "false" | "redacted" | "<redacted>" | "***" | "*****" | "..."
    ) || (lower.starts_with('<') && lower.ends_with('>'))
        || (lower.starts_with('{') && lower.ends_with('}'))
        || lower.chars().all(|character| character == '*')
        || (lower.ends_with("...") && lower.len() <= 12)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample_key() -> String {
        format!("sk-{}", "live0123456789")
    }

    fn sample_pem() -> String {
        format!(
            "-----BEGIN {} PRIVATE KEY-----\n{}\n-----END {} PRIVATE KEY-----\n",
            "RSA", "MIIEowIBAAKCAQEA", "RSA"
        )
    }

    #[test]
    fn detects_and_redacts_assignments_and_headers() {
        let text = format!(
            "API_KEY=hunter2\nmodel=gpt-test\nAuthorization: Bearer abc\n{}",
            sample_key()
        );
        let found = detect_secrets(&text);
        assert!(found.contains(&SecretKind::ApiKey));
        assert!(found.contains(&SecretKind::Authorization));
        assert!(found.contains(&SecretKind::Token));
        let redacted = redact_text(&text);
        assert!(!redacted.contains("hunter2"));
        assert!(!redacted.contains("Bearer abc"));
        assert!(!redacted.contains(&sample_key()));
        assert!(redacted.contains("model=gpt-test"));
    }

    #[test]
    fn placeholders_and_plain_text_are_untouched() {
        assert!(detect_secrets("model=test\napi_key=<redacted>\ntoken=<redacted>").is_empty());
        assert_eq!(redact_text("model=test"), "model=test");
    }

    #[test]
    fn redacts_private_keys_and_url_credentials() {
        let key = sample_pem();
        assert_eq!(detect_secrets(&key), vec![SecretKind::PrivateKey]);
        let redacted = redact_text(&key);
        assert!(!redacted.contains("MIIEow"));
        assert!(redacted.contains("redacted private key block"));

        let url = format!(
            "postgres://{}:{}@db.example.test:5432/app",
            "alice", "hunter2"
        );
        assert!(detect_secrets(&url).contains(&SecretKind::UrlCredentials));
        assert_eq!(
            redact_text(&url),
            "postgres://<redacted>@db.example.test:5432/app"
        );
    }

    #[test]
    fn redacts_credential_tokens() {
        let text = format!("key {} and end", sample_key());
        let redacted = redact_text(&text);
        assert!(!redacted.contains(&sample_key()));
        assert_eq!(redacted, "key <redacted> and end");
    }

    #[test]
    fn json_redaction_matches_sensitive_keys_recursively() {
        let mut value = json!({
            "name": "demo",
            "api_key": "hunter2",
            "nested": {"db_passwd": "hunter3", "note": "Authorization: Bearer abc"},
            "list": ["api_key=hunter4"],
        });
        redact_json(&mut value);
        assert_eq!(value["name"], "demo");
        assert_eq!(value["api_key"], "<redacted>");
        assert_eq!(value["nested"]["db_passwd"], "<redacted>");
        assert_eq!(value["nested"]["note"], "Authorization: <redacted>");
        assert_eq!(value["list"][0], "api_key=<redacted>");
    }
}
