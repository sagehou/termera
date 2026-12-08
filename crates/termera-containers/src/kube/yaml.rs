// SPDX-License-Identifier: GPL-3.0-only

//! A bounded YAML subset for kubeconfig files.
//!
//! kubeconfig files are machine-written: block mappings, block sequences,
//! quoted and plain scalars, and comments. This parser accepts that shape and
//! refuses everything it cannot interpret unambiguously — anchors, aliases,
//! tags, block scalars, and non-empty flow collections. Refusing is the point:
//! a silently misparsed cluster address or credential field would be worse than
//! a clear `unsupported` error.

use std::collections::BTreeMap;

use termera_domain::Error;

/// Maximum lines in a kubeconfig.
pub(crate) const MAX_LINES: usize = 20_000;
/// Maximum bytes in one line.
pub(crate) const MAX_LINE_BYTES: usize = 8 * 1024;
const MAX_DEPTH: usize = 16;

/// One decoded YAML value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Yaml {
    Scalar(String),
    Mapping(BTreeMap<String, Yaml>),
    Sequence(Vec<Yaml>),
}

impl Yaml {
    pub(crate) fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Mapping(map) => map.get(key),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Scalar(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn as_sequence(&self) -> Option<&[Self]> {
        match self {
            Self::Sequence(items) => Some(items),
            _ => None,
        }
    }

    pub(crate) fn as_mapping(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Mapping(map) => Some(map),
            _ => None,
        }
    }

    /// YAML booleans as kubeconfig writes them.
    pub(crate) fn as_bool(&self) -> Option<bool> {
        let value = self.as_str()?;
        if value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("yes")
            || value.eq_ignore_ascii_case("on")
        {
            return Some(true);
        }
        if value.eq_ignore_ascii_case("false")
            || value.eq_ignore_ascii_case("no")
            || value.eq_ignore_ascii_case("off")
        {
            return Some(false);
        }
        None
    }
}

/// Parse a kubeconfig document.
pub(crate) fn parse(text: &str) -> Result<Yaml, Error> {
    let mut parser = Parser::new(text)?;
    if parser.lines.is_empty() {
        return Err(Error::InvalidInput);
    }
    let indent = parser.lines[0].0;
    let value = parser.block_at(indent, 0)?;
    if parser.index != parser.lines.len() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}

struct Parser {
    lines: Vec<(usize, String)>,
    index: usize,
}

impl Parser {
    fn new(text: &str) -> Result<Self, Error> {
        let mut lines = Vec::new();
        let mut documents = 0_usize;
        for raw in text.lines() {
            if raw.len() > MAX_LINE_BYTES || lines.len() > MAX_LINES {
                return Err(Error::ResourceExhausted);
            }
            let content = strip_comment(raw);
            let trimmed = content.trim_end();
            if trimmed.trim().is_empty() {
                continue;
            }
            if trimmed.starts_with('%') {
                return Err(Error::Unsupported);
            }
            if trimmed == "---" {
                documents += 1;
                if documents > 1 {
                    return Err(Error::Unsupported);
                }
                continue;
            }
            if trimmed == "..." {
                break;
            }
            let body = trimmed.trim_start_matches(' ');
            let indent = trimmed.len() - body.len();
            if body.starts_with('\t') {
                return Err(Error::InvalidInput);
            }
            lines.push((indent, body.to_owned()));
        }
        Ok(Self { lines, index: 0 })
    }

    fn block_at(&mut self, indent: usize, depth: usize) -> Result<Yaml, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::ResourceExhausted);
        }
        let Some((line_indent, content)) = self.lines.get(self.index).cloned() else {
            return Err(Error::InvalidInput);
        };
        if line_indent != indent {
            return Err(Error::InvalidInput);
        }
        if is_sequence_item(&content) {
            self.sequence(indent, depth)
        } else {
            self.mapping(indent, depth)
        }
    }

    fn mapping(&mut self, indent: usize, depth: usize) -> Result<Yaml, Error> {
        let mut map = BTreeMap::new();
        while let Some((line_indent, content)) = self.lines.get(self.index).cloned() {
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err(Error::InvalidInput);
            }
            if is_sequence_item(&content) {
                break;
            }
            let (key, raw_value) = split_entry(&content)?;
            if map.contains_key(&key) {
                return Err(Error::InvalidInput);
            }
            self.index += 1;
            let value = if raw_value.is_empty() {
                match self.lines.get(self.index).cloned() {
                    Some((next_indent, _next)) if next_indent > indent => {
                        self.block_at(next_indent, depth + 1)?
                    }
                    Some((next_indent, next))
                        if next_indent == indent && is_sequence_item(&next) =>
                    {
                        self.sequence(indent, depth + 1)?
                    }
                    _ => Yaml::Scalar(String::new()),
                }
            } else {
                parse_value(&raw_value)?
            };
            map.insert(key, value);
        }
        Ok(Yaml::Mapping(map))
    }

    fn sequence(&mut self, indent: usize, depth: usize) -> Result<Yaml, Error> {
        let mut items = Vec::new();
        while let Some((line_indent, content)) = self.lines.get(self.index).cloned() {
            if line_indent != indent {
                break;
            }
            let Some(rest) = content.strip_prefix('-') else {
                break;
            };
            if !rest.is_empty() && !rest.starts_with(' ') {
                break;
            }
            let rest = rest.trim_start();
            if rest.is_empty() {
                self.index += 1;
                let value = match self.lines.get(self.index).cloned() {
                    Some((next_indent, _)) if next_indent > indent => {
                        self.block_at(next_indent, depth + 1)?
                    }
                    _ => Yaml::Scalar(String::new()),
                };
                items.push(value);
            } else if is_mapping_entry(rest) {
                self.lines[self.index] = (indent + 2, rest.to_owned());
                let value = self.mapping(indent + 2, depth + 1)?;
                items.push(value);
            } else {
                self.index += 1;
                items.push(parse_value(rest)?);
            }
        }
        Ok(Yaml::Sequence(items))
    }
}

fn is_sequence_item(content: &str) -> bool {
    content == "-" || content.starts_with("- ")
}

fn is_mapping_entry(text: &str) -> bool {
    if text.starts_with('"') || text.starts_with('\'') {
        return false;
    }
    split_entry(text).is_ok()
}

fn split_entry(content: &str) -> Result<(String, String), Error> {
    let bytes = content.as_bytes();
    let mut quote: Option<u8> = None;
    let mut index = 0_usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(open) = quote {
            if byte == open {
                if open == b'\'' && bytes.get(index + 1) == Some(&b'\'') {
                    index += 2;
                    continue;
                }
                quote = None;
            } else if byte == b'\\' && open == b'"' {
                index += 2;
                continue;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        } else if byte == b':' && (index + 1 == bytes.len() || bytes[index + 1] == b' ') {
            let key = parse_scalar(&content[..index])?;
            if key.is_empty() {
                return Err(Error::InvalidInput);
            }
            return Ok((key, content[index + 1..].trim().to_owned()));
        }
        index += 1;
    }
    Err(Error::InvalidInput)
}

fn parse_value(text: &str) -> Result<Yaml, Error> {
    let text = text.trim();
    if text == "{}" {
        return Ok(Yaml::Mapping(BTreeMap::new()));
    }
    if text == "[]" {
        return Ok(Yaml::Sequence(Vec::new()));
    }
    if text.starts_with('{') || text.starts_with('[') {
        return Err(Error::Unsupported);
    }
    Ok(Yaml::Scalar(parse_scalar(text)?))
}

fn parse_scalar(text: &str) -> Result<String, Error> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"') {
        return double_quoted(rest);
    }
    if let Some(rest) = text.strip_prefix('\'') {
        return single_quoted(rest);
    }
    if text.starts_with(['&', '*', '!', '|', '>', '@', '`']) {
        return Err(Error::Unsupported);
    }
    Ok(text.to_owned())
}

fn double_quoted(text: &str) -> Result<String, Error> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        match character {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('0') => out.push('\0'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('u') => {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        hex.push(chars.next().ok_or(Error::InvalidInput)?);
                    }
                    let code = u32::from_str_radix(&hex, 16).map_err(|_| Error::InvalidInput)?;
                    out.push(char::from_u32(code).ok_or(Error::InvalidInput)?);
                }
                _ => return Err(Error::InvalidInput),
            },
            other => out.push(other),
        }
    }
    Err(Error::InvalidInput)
}

fn single_quoted(text: &str) -> Result<String, Error> {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                return Ok(out);
            }
        } else {
            out.push(character);
        }
    }
    Err(Error::InvalidInput)
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut index = 0_usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(open) = quote {
            if byte == open {
                if open == b'\'' && bytes.get(index + 1) == Some(&b'\'') {
                    index += 2;
                    continue;
                }
                quote = None;
            } else if byte == b'\\' && open == b'"' {
                index += 2;
                continue;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        } else if byte == b'#' && (index == 0 || bytes[index - 1] == b' ') {
            return &line[..index];
        }
        index += 1;
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kubeconfig_shaped_document_is_decoded() {
        let text = r#"
apiVersion: v1
kind: Config
current-context: kind-termera # the selected context
clusters:
- cluster:
    certificate-authority-data: LS0tLS1CRUdJTi
    server: https://127.0.0.1:6443
  name: kind-termera
contexts:
- context:
    cluster: kind-termera
    user: kind-termera-user
    namespace: default
  name: kind-termera
users:
- name: kind-termera-user
  user:
    client-certificate-data: "YWJj"
    client-key-data: 'YWJj'
preferences: {}
"#;
        let value = parse(text).unwrap();
        assert_eq!(value.get("apiVersion").unwrap().as_str(), Some("v1"));
        assert_eq!(value.get("kind").unwrap().as_str(), Some("Config"));
        assert_eq!(
            value.get("current-context").unwrap().as_str(),
            Some("kind-termera")
        );
        let clusters = value.get("clusters").unwrap().as_sequence().unwrap();
        assert_eq!(clusters.len(), 1);
        let cluster = clusters[0].get("cluster").unwrap();
        assert_eq!(
            cluster.get("server").unwrap().as_str(),
            Some("https://127.0.0.1:6443")
        );
        assert_eq!(
            clusters[0].get("name").unwrap().as_str(),
            Some("kind-termera")
        );
        let context = value.get("contexts").unwrap().as_sequence().unwrap()[0]
            .get("context")
            .unwrap();
        assert_eq!(context.get("namespace").unwrap().as_str(), Some("default"));
        let users = value.get("users").unwrap().as_sequence().unwrap();
        assert_eq!(
            users[0]
                .get("user")
                .unwrap()
                .get("client-certificate-data")
                .unwrap()
                .as_str(),
            Some("YWJj")
        );
        assert_eq!(
            value
                .get("preferences")
                .unwrap()
                .as_mapping()
                .map_or(0, |map| map.len()),
            0
        );
    }

    #[test]
    fn inline_sequences_and_quoted_scalars_are_supported() {
        let value = parse("items:\n  - name: one\n  - name: two\nnames: []\n").unwrap();
        let items = value.get("items").unwrap().as_sequence().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].get("name").unwrap().as_str(), Some("two"));
        assert_eq!(value.get("names").unwrap().as_sequence().unwrap().len(), 0);

        let value = parse("a: \"x: y # not a comment\"\nb: 'it''s'\nc: plain#value\n").unwrap();
        assert_eq!(
            value.get("a").unwrap().as_str(),
            Some("x: y # not a comment")
        );
        assert_eq!(value.get("b").unwrap().as_str(), Some("it's"));
        assert_eq!(value.get("c").unwrap().as_str(), Some("plain#value"));
    }

    #[test]
    fn unsupported_constructs_are_refused_rather_than_guessed() {
        for text in [
            "a: &anchor value\n",
            "a: *alias\n",
            "a: !!str value\n",
            "a: |\n  block\n",
            "a: {b: c}\n",
            "a: [1, 2]\n",
            "---\na: 1\n---\nb: 2\n",
            "%YAML 1.2\n",
        ] {
            assert_eq!(parse(text), Err(Error::Unsupported), "{text:?}");
        }
    }

    #[test]
    fn malformed_documents_are_rejected() {
        for text in [
            "",
            "a: \"unterminated\n",
            "a: b\n  c: d\n",
            "a: 1\na: 2\n",
            "not a mapping\n",
            "\tkey: value\n",
        ] {
            assert_eq!(parse(text), Err(Error::InvalidInput), "{text:?}");
        }
    }

    #[test]
    fn booleans_are_recognised_in_their_written_forms() {
        let value = parse("a: true\nb: False\nc: yes\nd: maybe\n").unwrap();
        assert_eq!(value.get("a").unwrap().as_bool(), Some(true));
        assert_eq!(value.get("b").unwrap().as_bool(), Some(false));
        assert_eq!(value.get("c").unwrap().as_bool(), Some(true));
        assert_eq!(value.get("d").unwrap().as_bool(), None);
    }

    #[test]
    fn oversized_documents_are_refused() {
        let long = format!("a: {}", "x".repeat(MAX_LINE_BYTES + 1));
        assert_eq!(parse(&long), Err(Error::ResourceExhausted));
    }
}
