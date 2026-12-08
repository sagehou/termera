// SPDX-License-Identifier: GPL-3.0-only

//! Execution scope for agent tools.
//!
//! A grant lists the sessions, connections, workspace roots, host access and
//! tools that one agent run may use. A tool call is checked against the grant
//! before an executor sees it, so the agent cannot reach a resource the caller
//! did not grant.

use termera_domain::{ConnectionId, Error, Owner, SessionId};

use crate::{bounded::BoundedSet, context::ToolCall, runtime::CallScope, tools::ToolDefinition};

/// Most sessions one grant may include.
pub const MAX_SCOPE_SESSIONS: usize = 64;
/// Most connections one grant may include.
pub const MAX_SCOPE_CONNECTIONS: usize = 64;
/// Most workspace roots one grant may include.
pub const MAX_WORKSPACE_ROOTS: usize = 8;
/// Most tools one grant may include.
pub const MAX_SCOPE_TOOLS: usize = 64;
/// Longest path accepted.
pub const MAX_PATH_CHARS: usize = 4_096;

/// The resource a tool call addresses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolTarget {
    Session(SessionId),
    Connection(ConnectionId),
    Path(String),
    Host,
    None,
}

impl ToolTarget {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Session(_) => "session",
            Self::Connection(_) => "connection",
            Self::Path(_) => "path",
            Self::Host => "host",
            Self::None => "none",
        }
    }

    /// A short display value for an audit entry or confirmation preview.
    pub fn display(&self) -> String {
        match self {
            Self::Session(id) => format!("session {id}"),
            Self::Connection(id) => format!("connection {id}"),
            Self::Path(path) => format!("path {path}"),
            Self::Host => "local host".to_owned(),
            Self::None => "no target".to_owned(),
        }
    }
}

/// The resources one agent run may use.
#[derive(Clone, Debug)]
pub struct ScopeGrant {
    owner: Owner,
    sessions: BoundedSet<SessionId>,
    connections: BoundedSet<ConnectionId>,
    roots: Vec<String>,
    host: bool,
    tools: BoundedSet<String>,
}

impl ScopeGrant {
    pub fn new(owner: Owner) -> Self {
        Self {
            owner,
            sessions: BoundedSet::new(MAX_SCOPE_SESSIONS),
            connections: BoundedSet::new(MAX_SCOPE_CONNECTIONS),
            roots: Vec::new(),
            host: false,
            tools: BoundedSet::new(MAX_SCOPE_TOOLS),
        }
    }

    pub const fn owner(&self) -> Owner {
        self.owner
    }

    pub fn allow_session(&mut self, id: SessionId) -> Result<(), Error> {
        if self.sessions.insert(id) {
            Ok(())
        } else {
            Err(Error::ResourceExhausted)
        }
    }

    pub fn allow_connection(&mut self, id: ConnectionId) -> Result<(), Error> {
        if self.connections.insert(id) {
            Ok(())
        } else {
            Err(Error::ResourceExhausted)
        }
    }

    pub fn allow_root(&mut self, path: &str) -> Result<(), Error> {
        let normalized = normalize_path(path)?;
        if !self.roots.contains(&normalized) {
            if self.roots.len() >= MAX_WORKSPACE_ROOTS {
                return Err(Error::ResourceExhausted);
            }
            self.roots.push(normalized);
        }
        Ok(())
    }

    pub fn allow_host(&mut self) {
        self.host = true;
    }

    pub fn allow_tool(&mut self, name: &str) -> Result<(), Error> {
        if !valid_tool_name(name) {
            return Err(Error::InvalidInput);
        }
        if self.tools.insert(name.to_owned()) {
            Ok(())
        } else {
            Err(Error::ResourceExhausted)
        }
    }

    pub fn permits_tool(&self, name: &str) -> Result<(), Error> {
        if self.tools.contains(&name.to_owned()) {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }

    /// Whether the target is inside this grant.
    pub fn permits(&self, target: &ToolTarget) -> Result<(), Error> {
        match target {
            ToolTarget::Session(id) => {
                if self.sessions.contains(id) {
                    Ok(())
                } else {
                    Err(Error::PermissionDenied)
                }
            }
            ToolTarget::Connection(id) => {
                if self.connections.contains(id) {
                    Ok(())
                } else {
                    Err(Error::PermissionDenied)
                }
            }
            ToolTarget::Path(path) => {
                let path = normalize_path(path)?;
                if self.roots.iter().any(|root| root_contains(root, &path)) {
                    Ok(())
                } else {
                    Err(Error::PermissionDenied)
                }
            }
            ToolTarget::Host => {
                if self.host {
                    Ok(())
                } else {
                    Err(Error::PermissionDenied)
                }
            }
            ToolTarget::None => Ok(()),
        }
    }

    pub fn sessions(&self) -> impl Iterator<Item = &SessionId> + '_ {
        self.sessions.iter()
    }

    pub fn tools(&self) -> impl Iterator<Item = &String> + '_ {
        self.tools.iter()
    }

    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    pub const fn allows_host(&self) -> bool {
        self.host
    }
}

/// One executor call, after the agent checked its scope and policy.
pub struct ToolExecution<'a> {
    scope: &'a CallScope,
    grants: &'a ScopeGrant,
    target: &'a ToolTarget,
    call: &'a ToolCall,
    definition: &'a ToolDefinition,
}

impl<'a> ToolExecution<'a> {
    pub fn new(
        scope: &'a CallScope,
        grants: &'a ScopeGrant,
        target: &'a ToolTarget,
        call: &'a ToolCall,
        definition: &'a ToolDefinition,
    ) -> Self {
        Self {
            scope,
            grants,
            target,
            call,
            definition,
        }
    }

    pub const fn scope(&self) -> &'a CallScope {
        self.scope
    }

    pub const fn grants(&self) -> &'a ScopeGrant {
        self.grants
    }

    pub const fn target(&self) -> &'a ToolTarget {
        self.target
    }

    pub const fn call(&self) -> &'a ToolCall {
        self.call
    }

    pub const fn definition(&self) -> &'a ToolDefinition {
        self.definition
    }

    /// Re-check the grant immediately before doing work.
    pub fn check(&self) -> Result<(), Error> {
        self.scope.check()?;
        self.grants.permits(self.target)
    }
}

/// Normalize an absolute path without touching the filesystem.
///
/// Both `/` and `\` are separators so a Windows-style path cannot escape a
/// grant on a different host. `.` components are removed and `..` may not move
/// above the root.
pub fn normalize_path(path: &str) -> Result<String, Error> {
    if path.is_empty()
        || path.len() > MAX_PATH_CHARS
        || path.chars().any(char::is_control)
        || (path.contains(':') && !has_drive_prefix(path))
    {
        return Err(Error::InvalidInput);
    }
    let (prefix, rest) = if let Some(rest) = path.strip_prefix('/') {
        ("/", rest)
    } else if has_drive_prefix(path) {
        (&path[..2], &path[2..])
    } else {
        return Err(Error::InvalidInput);
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in rest.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(Error::PermissionDenied);
                }
            }
            _ => {
                if segment.len() > 255 || segment.contains(':') {
                    return Err(Error::InvalidInput);
                }
                parts.push(segment);
            }
        }
    }
    let joined = parts.join("/");
    if prefix == "/" {
        Ok(format!("/{joined}"))
    } else if joined.is_empty() {
        Ok(format!("{prefix}/"))
    } else {
        Ok(format!("{prefix}/{joined}"))
    }
}

fn has_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn root_contains(root: &str, path: &str) -> bool {
    if root == "/" {
        return path.starts_with('/');
    }
    if path == root {
        return true;
    }
    let prefix = if root.ends_with('/') {
        root.to_owned()
    } else {
        format!("{root}/")
    };
    path.starts_with(&prefix)
}

/// Validate a tool name for a scope grant.
pub fn valid_tool_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    name.len() <= 64
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use termera_domain::{TenantId, UserId};

    use super::*;

    fn owner() -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        }
    }

    #[test]
    fn paths_are_normalized_and_cannot_escape() {
        assert_eq!(
            normalize_path("/work/proj/./src").unwrap(),
            "/work/proj/src"
        );
        assert_eq!(normalize_path("/work/proj/../a").unwrap(), "/work/a");
        assert_eq!(normalize_path("/").unwrap(), "/");
        assert_eq!(
            normalize_path("C:\\Work\\Proj\\..\\a").unwrap(),
            "C:/Work/a"
        );
        assert_eq!(normalize_path("C:\\").unwrap(), "C:/");
        assert_eq!(
            normalize_path("/work/../../etc"),
            Err(Error::PermissionDenied)
        );
        assert_eq!(normalize_path("relative/path"), Err(Error::InvalidInput));
        assert_eq!(normalize_path("/work/a:b"), Err(Error::InvalidInput));
        assert_eq!(normalize_path(""), Err(Error::InvalidInput));
    }

    #[test]
    fn grants_admit_only_the_named_resources() {
        let mut grant = ScopeGrant::new(owner());
        let session = SessionId::new(1).unwrap();
        let connection = ConnectionId::new(2).unwrap();
        grant.allow_session(session).unwrap();
        grant.allow_connection(connection).unwrap();
        grant.allow_root("/work").unwrap();
        grant.allow_tool("terminal.read").unwrap();

        assert!(grant.permits(&ToolTarget::Session(session)).is_ok());
        assert_eq!(
            grant.permits(&ToolTarget::Session(SessionId::new(3).unwrap())),
            Err(Error::PermissionDenied)
        );
        assert!(grant.permits(&ToolTarget::Connection(connection)).is_ok());
        assert!(
            grant
                .permits(&ToolTarget::Path("/work/a".to_owned()))
                .is_ok()
        );
        assert_eq!(
            grant.permits(&ToolTarget::Path("/workspace/a".to_owned())),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            grant.permits(&ToolTarget::Path("/work/../etc".to_owned())),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            grant.permits(&ToolTarget::Host),
            Err(Error::PermissionDenied)
        );
        assert!(grant.permits(&ToolTarget::None).is_ok());
        assert!(grant.permits_tool("terminal.read").is_ok());
        assert_eq!(
            grant.permits_tool("terminal.send"),
            Err(Error::PermissionDenied)
        );
        assert_eq!(grant.allow_tool("Terminal.Read"), Err(Error::InvalidInput));
    }

    #[test]
    fn root_grants_cover_the_whole_tree_only() {
        assert!(root_contains("/work", "/work"));
        assert!(root_contains("/work", "/work/a/b"));
        assert!(!root_contains("/work", "/workbench"));
        assert!(root_contains("/", "/etc/passwd"));
        assert!(root_contains("C:/work", "C:/work/file"));
    }
}
