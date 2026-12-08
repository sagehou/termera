// SPDX-License-Identifier: GPL-3.0-only

//! SQL identifier and placeholder helpers shared by the workbench services.

use termera_domain::Error;

use crate::DatabaseEngine;

pub(crate) const MAX_IDENTIFIER_BYTES: usize = 256;

pub(crate) fn is_sql_engine(engine: DatabaseEngine) -> bool {
    matches!(
        engine,
        DatabaseEngine::Sqlite
            | DatabaseEngine::PostgreSql
            | DatabaseEngine::CockroachDb
            | DatabaseEngine::MySql
            | DatabaseEngine::MariaDb
            | DatabaseEngine::TiDb
            | DatabaseEngine::Rqlite
    )
}

pub(crate) fn validate_identifier(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > MAX_IDENTIFIER_BYTES
        || name.trim().is_empty()
        || name.chars().any(char::is_control)
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

/// Quote one SQL identifier. The name is preserved literally; quotes are
/// doubled, so the returned fragment cannot terminate the identifier.
pub(crate) fn quote_identifier(engine: DatabaseEngine, name: &str) -> Result<String, Error> {
    validate_identifier(name)?;
    let quote = match engine {
        DatabaseEngine::MySql | DatabaseEngine::MariaDb | DatabaseEngine::TiDb => '`',
        _ => '"',
    };
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push(quote);
    for character in name.chars() {
        if character == quote {
            quoted.push(quote);
        }
        quoted.push(character);
    }
    quoted.push(quote);
    Ok(quoted)
}

/// Return the engine's one-based parameter placeholder, or `?` for engines
/// without numbered placeholders.
pub(crate) fn placeholder(engine: DatabaseEngine, index: usize) -> String {
    if matches!(
        engine,
        DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb
    ) {
        format!("${index}")
    } else {
        "?".to_owned()
    }
}

pub(crate) fn placeholders(engine: DatabaseEngine, count: usize) -> String {
    (1..=count)
        .map(|index| placeholder(engine, index))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A table qualified for one SQL engine. Database and schema names are
/// optional; the engine's current database or default schema applies when a
/// segment is absent. The builder validates each segment, and rendering
/// enforces the engine's routing boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SqlTable {
    database: Option<String>,
    schema: Option<String>,
    table: String,
}

impl SqlTable {
    pub fn new(table: impl Into<String>) -> Result<Self, Error> {
        let table = table.into();
        validate_identifier(&table)?;
        Ok(Self {
            database: None,
            schema: None,
            table,
        })
    }

    pub fn in_database(mut self, database: impl Into<String>) -> Result<Self, Error> {
        let database = database.into();
        validate_identifier(&database)?;
        self.database = Some(database);
        Ok(self)
    }

    pub fn in_schema(mut self, schema: impl Into<String>) -> Result<Self, Error> {
        let schema = schema.into();
        validate_identifier(&schema)?;
        self.schema = Some(schema);
        Ok(self)
    }

    pub fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    pub fn schema(&self) -> Option<&str> {
        self.schema.as_deref()
    }

    pub fn table(&self) -> &str {
        &self.table
    }

    pub(crate) fn render(&self, engine: DatabaseEngine) -> Result<String, Error> {
        let table = quote_identifier(engine, &self.table)?;
        match engine {
            DatabaseEngine::Sqlite | DatabaseEngine::Rqlite => {
                if self.schema.is_some() {
                    return Err(Error::InvalidInput);
                }
                if engine == DatabaseEngine::Rqlite && self.database.is_some() {
                    return Err(Error::InvalidInput);
                }
                match &self.database {
                    Some(database) => Ok(format!(
                        "{}.{}",
                        quote_identifier(engine, database)?,
                        table
                    )),
                    None => Ok(table),
                }
            }
            DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb => {
                if self.database.is_some() {
                    return Err(Error::InvalidInput);
                }
                match &self.schema {
                    Some(schema) => Ok(format!(
                        "{}.{}",
                        quote_identifier(engine, schema)?,
                        table
                    )),
                    None => Ok(table),
                }
            }
            DatabaseEngine::MySql | DatabaseEngine::MariaDb | DatabaseEngine::TiDb => {
                if self.schema.is_some() {
                    return Err(Error::InvalidInput);
                }
                match &self.database {
                    Some(database) => Ok(format!(
                        "{}.{}",
                        quote_identifier(engine, database)?,
                        table
                    )),
                    None => Ok(table),
                }
            }
            _ => Err(Error::Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_validated_and_quoted_per_engine() {
        assert_eq!(
            quote_identifier(DatabaseEngine::Sqlite, ""),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            quote_identifier(DatabaseEngine::Sqlite, " "),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            quote_identifier(DatabaseEngine::Sqlite, "bad\nname"),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            quote_identifier(DatabaseEngine::Sqlite, &"x".repeat(MAX_IDENTIFIER_BYTES + 1)),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            quote_identifier(DatabaseEngine::Sqlite, "items").unwrap(),
            "\"items\""
        );
        assert_eq!(
            quote_identifier(DatabaseEngine::Sqlite, "a\"b").unwrap(),
            "\"a\"\"b\""
        );
        assert_eq!(
            quote_identifier(DatabaseEngine::MySql, "a`b").unwrap(),
            "`a``b`"
        );
    }

    #[test]
    fn placeholders_follow_engine_syntax() {
        assert_eq!(placeholder(DatabaseEngine::PostgreSql, 3), "$3");
        assert_eq!(placeholder(DatabaseEngine::CockroachDb, 2), "$2");
        assert_eq!(placeholder(DatabaseEngine::Sqlite, 3), "?");
        assert_eq!(
            placeholders(DatabaseEngine::PostgreSql, 3),
            "$1, $2, $3"
        );
        assert_eq!(placeholders(DatabaseEngine::MySql, 2), "?, ?");
        assert!(placeholders(DatabaseEngine::Sqlite, 0).is_empty());
    }

    #[test]
    fn table_rendering_enforces_engine_routing() {
        let table = SqlTable::new("items").unwrap();
        assert_eq!(
            table.render(DatabaseEngine::Sqlite).unwrap(),
            "\"items\""
        );
        assert_eq!(
            table
                .clone()
                .in_database("main")
                .unwrap()
                .render(DatabaseEngine::Sqlite)
                .unwrap(),
            "\"main\".\"items\""
        );
        assert_eq!(
            table
                .clone()
                .in_schema("public")
                .unwrap()
                .render(DatabaseEngine::PostgreSql)
                .unwrap(),
            "\"public\".\"items\""
        );
        assert_eq!(
            table
                .clone()
                .in_database("app")
                .unwrap()
                .render(DatabaseEngine::MySql)
                .unwrap(),
            "`app`.`items`"
        );
        assert_eq!(
            table
                .clone()
                .in_database("app")
                .unwrap()
                .render(DatabaseEngine::PostgreSql),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            table
                .clone()
                .in_schema("public")
                .unwrap()
                .render(DatabaseEngine::MySql),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            table
                .clone()
                .in_database("app")
                .unwrap()
                .render(DatabaseEngine::Rqlite),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            table.render(DatabaseEngine::Redis),
            Err(Error::Unsupported)
        );
    }
}
