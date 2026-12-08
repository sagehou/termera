// SPDX-License-Identifier: GPL-3.0-only

//! Shared validation and escaping for profile and resource identifiers.
//!
//! Every identifier that reaches a request path is checked against its grammar
//! and percent-encoded before it is joined into a URL. Validation alone would
//! be brittle across the Docker Engine API, the Kubernetes API, and the
//! different object kinds; encoding keeps a rejected grammar from becoming a
//! path traversal.

use std::path::Path;

use crate::{MAX_HOST_BYTES, MAX_LABEL_BYTES, MAX_PATH_BYTES};

/// A display name, a host, a kubeconfig context, or an image reference.
pub(crate) fn valid_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_LABEL_BYTES
        && !text.trim().is_empty()
        && !text.chars().any(char::is_control)
}

/// A bare host or IP address, without user info, a path or an embedded port.
pub(crate) fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_BYTES
        && !host
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        && !host.contains(['@', '/', '?', '#', '\\'])
        && (!host.contains(':') || host.parse::<std::net::Ipv6Addr>().is_ok())
}

/// An absolute filesystem path that is safe to hand to a transport.
pub(crate) fn valid_absolute_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_PATH_BYTES
        && !bytes.contains(&0)
        && path.is_absolute()
        && !path.to_string_lossy().chars().any(char::is_control)
}

/// An RFC 1123 label: a Kubernetes namespace or a single DNS segment.
pub(crate) fn valid_dns_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 63
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && text.bytes().next().is_some_and(|byte| byte != b'-')
        && text.bytes().next_back().is_some_and(|byte| byte != b'-')
}

/// An RFC 1123 subdomain: a Kubernetes object name.
pub(crate) fn valid_dns_subdomain(text: &str) -> bool {
    !text.is_empty() && text.len() <= 253 && text.split('.').all(valid_dns_label)
}

/// A Docker container identifier or name. The daemon accepts a unique prefix,
/// so short identifiers stay allowed; the grammar is what keeps them from
/// changing the request path.
pub(crate) fn valid_runtime_object(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        && text.bytes().next().is_some_and(|byte| byte != b'-')
        && !text.contains("..")
}

/// A Docker image reference such as `registry:5000/team/app:1.2` or
/// `sha256:<digest>`. The grammar is intentionally narrower than the image
/// specification: it refuses characters that would change the request path.
pub(crate) fn valid_image_reference(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 256
        && !text.contains("..")
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'.' | b'-' | b'/' | b':' | b'@' | b'+')
        })
}

/// Percent-encode one path segment. Unreserved characters pass through so
/// ordinary names stay readable in traces.
pub(crate) fn encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            encoded.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_names_follow_the_kubernetes_grammar() {
        assert!(valid_dns_label("default"));
        assert!(valid_dns_label("kube-system"));
        assert!(valid_dns_label("team1"));
        assert!(!valid_dns_label(""));
        assert!(!valid_dns_label("Team"));
        assert!(!valid_dns_label("-team"));
        assert!(!valid_dns_label("team-"));
        assert!(!valid_dns_label("team_system"));
        assert!(!valid_dns_label(&"a".repeat(64)));
        assert!(valid_dns_subdomain("app.example"));
        assert!(valid_dns_subdomain("app-1"));
        assert!(!valid_dns_subdomain("app..example"));
        assert!(!valid_dns_subdomain(".app"));
    }

    #[test]
    fn runtime_identifiers_cannot_escape_a_path_segment() {
        assert!(valid_runtime_object("2c1a1d7b0d5c"));
        assert!(valid_runtime_object("web.1"));
        assert!(valid_runtime_object("team_app-1"));
        assert!(!valid_runtime_object(""));
        assert!(!valid_runtime_object("../etc"));
        assert!(!valid_runtime_object("a/b"));
        assert!(!valid_runtime_object("a b"));
        assert!(!valid_runtime_object("a?b"));
        assert!(!valid_runtime_object(&"a".repeat(129)));
        assert!(valid_image_reference("nginx:1.27"));
        assert!(valid_image_reference("registry:5000/team/app@sha256:abc"));
        assert!(!valid_image_reference("nginx 1.27"));
        assert!(!valid_image_reference("../nginx"));
        assert!(!valid_image_reference("nginx?x=1"));
    }

    #[test]
    fn segments_encode_reserved_characters() {
        assert_eq!(encode_segment("web-1"), "web-1");
        assert_eq!(encode_segment("a/b"), "a%2Fb");
        assert_eq!(encode_segment("a b"), "a%20b");
        assert_eq!(encode_segment("a%b"), "a%25b");
        assert_eq!(encode_segment("ü"), "%C3%BC");
    }

    #[test]
    fn paths_must_be_absolute_and_bounded() {
        assert!(valid_absolute_path(
            &std::env::temp_dir().join("docker.sock")
        ));
        assert!(!valid_absolute_path(Path::new("var/run/docker.sock")));
        assert!(!valid_absolute_path(Path::new("")));
    }

    #[test]
    fn hosts_exclude_user_info_paths_and_pseudo_ports() {
        assert!(valid_host("docker.example"));
        assert!(valid_host("127.0.0.1"));
        assert!(valid_host("::1"));
        assert!(!valid_host("user@docker.example"));
        assert!(!valid_host("docker.example/path"));
        assert!(!valid_host("docker.example:2376"));
        assert!(!valid_host("docker example"));
    }
}
