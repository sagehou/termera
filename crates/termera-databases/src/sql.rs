// SPDX-License-Identifier: GPL-3.0-only

//! Conservative SQL text checks shared by the network adapters.
//!
//! The adapters send exactly one statement. SQLite can ask its parser whether a
//! statement is read-only; the network engines cannot, so this module provides a
//! small lexical guard for statement count and the read-only profile allowlist.
//! It is intentionally conservative: if the scanner cannot prove that the text is
//! harmless, execution is refused.

use termera_domain::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SqlDialect {
    MySql,
    PostgreSql,
    Sqlite,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SqlFacts {
    pub(crate) first_keyword: String,
    pub(crate) single_statement: bool,
}

/// Inspect SQL without executing it. Returns `invalid_input` for empty or
/// comment-only text and `unsupported` for MySQL executable comments, which can
/// hide additional statements.
pub(crate) fn inspect(sql: &str, dialect: SqlDialect) -> Result<SqlFacts, Error> {
    let mut scanner = Scanner::new(sql.as_bytes(), dialect);
    scanner.skip_trivia()?;
    let first_keyword = scanner
        .keyword()
        .ok_or(Error::InvalidInput)?
        .to_ascii_uppercase();
    let single_statement = scanner.rest_has_no_statement();
    Ok(SqlFacts {
        first_keyword,
        single_statement,
    })
}

/// Reject scripts and MySQL executable comments before a driver can execute
/// anything.
pub(crate) fn ensure_single_statement(sql: &str, dialect: SqlDialect) -> Result<SqlFacts, Error> {
    let facts = inspect(sql, dialect)?;
    if !facts.single_statement {
        return Err(Error::Unsupported);
    }
    Ok(facts)
}

/// A read-only profile may run queries and diagnostics, but not statements that
/// can change session or transaction state. The engine's read-only session mode
/// remains the primary write boundary.
pub(crate) fn ensure_read_only(sql: &str, dialect: SqlDialect) -> Result<(), Error> {
    let facts = ensure_single_statement(sql, dialect)?;
    if matches!(
        facts.first_keyword.as_str(),
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" | "TABLE" | "WITH"
    ) {
        Ok(())
    } else {
        Err(Error::PermissionDenied)
    }
}

struct Scanner<'a> {
    bytes: &'a [u8],
    index: usize,
    dialect: SqlDialect,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8], dialect: SqlDialect) -> Self {
        Self {
            bytes,
            index: 0,
            dialect,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.bytes[self.index..].starts_with(prefix)
    }

    /// Skip whitespace and comments. MySQL executable comments are rejected
    /// because their contents can include statements that a plain comment scan
    /// would not see.
    fn skip_trivia(&mut self) -> Result<(), Error> {
        loop {
            while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
                self.index += 1;
            }
            if self.starts_with(b"--") {
                self.skip_line();
                continue;
            }
            if self.dialect == SqlDialect::MySql && self.peek() == Some(b'#') {
                self.skip_line();
                continue;
            }
            if self.starts_with(b"/*") {
                if self.dialect == SqlDialect::MySql && self.starts_with(b"/*!") {
                    return Err(Error::Unsupported);
                }
                self.skip_block_comment();
                continue;
            }
            return Ok(());
        }
    }

    fn skip_line(&mut self) {
        while let Some(byte) = self.peek() {
            self.index += 1;
            if byte == b'\n' {
                break;
            }
        }
    }

    fn skip_block_comment(&mut self) {
        self.index += 2;
        let mut depth = 1_usize;
        while let Some(byte) = self.peek() {
            self.index += 1;
            if byte == b'/' && self.peek() == Some(b'*') {
                self.index += 1;
                depth += 1;
            } else if byte == b'*' && self.peek() == Some(b'/') {
                self.index += 1;
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
        }
    }

    fn keyword(&mut self) -> Option<&'a str> {
        let start = self.index;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$')
        {
            self.index += 1;
        }
        if start == self.index {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.index]).ok()
    }

    /// Walk the remaining text and report whether a top-level semicolon is
    /// followed by anything other than whitespace or comments.
    fn rest_has_no_statement(&mut self) -> bool {
        loop {
            if self.skip_trivia().is_err() {
                return false;
            }
            let Some(byte) = self.peek() else {
                return true;
            };
            match byte {
                b';' => {
                    self.index += 1;
                    if self.skip_trivia().is_err() {
                        return false;
                    }
                    return self.index >= self.bytes.len();
                }
                b'\'' => self.skip_quoted(b'\'', self.single_quote_uses_backslash()),
                b'"' => self.skip_quoted(b'"', false),
                b'`' if matches!(self.dialect, SqlDialect::MySql | SqlDialect::Sqlite) => {
                    self.skip_quoted(b'`', false);
                }
                b'$' if self.dialect == SqlDialect::PostgreSql => {
                    if !self.skip_dollar_quote() {
                        self.index += 1;
                    }
                }
                _ => self.index += 1,
            }
        }
    }

    fn single_quote_uses_backslash(&self) -> bool {
        if self.dialect == SqlDialect::MySql {
            return true;
        }
        if self.index == 0 {
            return false;
        }
        let previous = self.bytes[self.index - 1];
        if matches!(previous, b'E' | b'e')
            && (self.index < 2 || !is_identifier_byte(self.bytes[self.index - 2]))
        {
            return true;
        }
        previous == b'&'
            && self.index >= 2
            && matches!(self.bytes[self.index - 2], b'U' | b'u')
            && (self.index < 3 || !is_identifier_byte(self.bytes[self.index - 3]))
    }

    fn skip_quoted(&mut self, quote: u8, backslash_escapes: bool) {
        self.index += 1;
        while let Some(byte) = self.peek() {
            self.index += 1;
            if byte == quote {
                if self.peek() == Some(quote) {
                    self.index += 1;
                } else {
                    return;
                }
            } else if backslash_escapes && byte == b'\\' {
                self.index = (self.index + 1).min(self.bytes.len());
            }
        }
    }

    /// Skip a PostgreSQL dollar-quoted string. Returns false when the `$` is a
    /// positional parameter or another token rather than a quote opener.
    fn skip_dollar_quote(&mut self) -> bool {
        let start = self.index;
        let mut end = start + 1;
        match self.bytes.get(end).copied() {
            Some(b'$') => {}
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' => {
                end += 1;
                while self
                    .bytes
                    .get(end)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    end += 1;
                }
                if self.bytes.get(end) != Some(&b'$') {
                    return false;
                }
            }
            _ => return false,
        }
        let tag_end = end + 1;
        let tag = &self.bytes[start..tag_end];
        self.index = tag_end;
        while self.index + tag.len() <= self.bytes.len() {
            if &self.bytes[self.index..self.index + tag.len()] == tag {
                self.index += tag.len();
                return true;
            }
            self.index += 1;
        }
        self.index = self.bytes.len();
        true
    }
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_statement_keyword_and_rejects_scripts() {
        assert_eq!(
            inspect("  /* note */ SELECT 1", SqlDialect::PostgreSql)
                .unwrap()
                .first_keyword,
            "SELECT"
        );
        assert!(ensure_single_statement("SELECT 1;", SqlDialect::MySql).is_ok());
        assert!(ensure_single_statement("SELECT 1; -- done", SqlDialect::MySql).is_ok());
        assert_eq!(
            ensure_single_statement("SELECT 1; SELECT 2", SqlDialect::PostgreSql),
            Err(Error::Unsupported)
        );
        assert_eq!(
            ensure_single_statement("SELECT 1; SELECT 2", SqlDialect::MySql),
            Err(Error::Unsupported)
        );
        assert_eq!(inspect("", SqlDialect::MySql), Err(Error::InvalidInput));
        assert_eq!(
            inspect("-- only a comment", SqlDialect::MySql),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            ensure_single_statement("/*!40101 SET NAMES utf8 */", SqlDialect::MySql),
            Err(Error::Unsupported)
        );
    }

    #[test]
    fn ignores_separators_inside_quoted_text_and_comments() {
        assert!(ensure_single_statement("SELECT ';'", SqlDialect::PostgreSql).is_ok());
        assert!(ensure_single_statement("SELECT 'it'';''s'", SqlDialect::MySql).is_ok());
        assert!(ensure_single_statement("SELECT \"a;b\"", SqlDialect::PostgreSql).is_ok());
        assert!(ensure_single_statement("SELECT `a;b`", SqlDialect::MySql).is_ok());
        assert!(ensure_single_statement("SELECT $$a;b$$", SqlDialect::PostgreSql).is_ok());
        assert!(
            ensure_single_statement("SELECT $tag$ a; b; $tag$", SqlDialect::PostgreSql).is_ok()
        );
        assert!(ensure_single_statement("SELECT 1 /* ; */", SqlDialect::PostgreSql).is_ok());
        assert!(
            ensure_single_statement("SELECT 1 /* nested /* ; */ */", SqlDialect::PostgreSql)
                .is_ok()
        );
        assert!(ensure_single_statement("SELECT E'it\\';s'", SqlDialect::PostgreSql).is_ok());
        assert!(
            ensure_single_statement("SELECT 'it\\'; SELECT 2", SqlDialect::PostgreSql).is_err()
        );
    }

    #[test]
    fn sqlite_dialect_handles_its_own_quoting_rules() {
        assert!(ensure_single_statement("SELECT 'a;b'", SqlDialect::Sqlite).is_ok());
        assert!(ensure_single_statement("SELECT `a;b`", SqlDialect::Sqlite).is_ok());
        assert_eq!(
            ensure_single_statement("SELECT 1; SELECT 2", SqlDialect::Sqlite),
            Err(Error::Unsupported)
        );
        assert!(ensure_read_only("SELECT 1", SqlDialect::Sqlite).is_ok());
        assert_eq!(
            ensure_read_only("INSERT INTO t VALUES (1)", SqlDialect::Sqlite),
            Err(Error::PermissionDenied)
        );
    }

    #[test]
    fn read_only_profiles_allow_queries_and_reject_state_changes() {
        assert!(ensure_read_only("SELECT 1", SqlDialect::PostgreSql).is_ok());
        assert!(
            ensure_read_only("WITH x AS (SELECT 1) SELECT * FROM x", SqlDialect::MySql).is_ok()
        );
        assert!(ensure_read_only("SHOW TABLES", SqlDialect::MySql).is_ok());
        assert_eq!(
            ensure_read_only("INSERT INTO t VALUES (1)", SqlDialect::PostgreSql),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            ensure_read_only("SET SESSION TRANSACTION READ WRITE", SqlDialect::MySql),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            ensure_read_only("BEGIN", SqlDialect::PostgreSql),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            ensure_read_only("SELECT 1; DELETE FROM t", SqlDialect::MySql),
            Err(Error::Unsupported)
        );
    }
}
