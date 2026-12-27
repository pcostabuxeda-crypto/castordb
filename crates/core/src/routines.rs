//! Functions and procedures stored in the database, and the SQL that creates them.

use crate::browse::literal;
use crate::query::QueryOptions;
use crate::types::Row;
use crate::{DatabaseDriver, DbError, DriverKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routine {
    pub schema: Option<String>,
    pub name: String,
    /// Tells apart PostgreSQL functions with the same name. Empty elsewhere,
    /// except in DuckDB.
    pub arguments: String,
    /// `function`, `procedure`, `macro`, `package`, `package body`.
    pub kind: String,
    /// How the server finds it again.
    key: String,
}

impl Routine {
    pub fn display_name(&self) -> String {
        let name = match &self.schema {
            Some(schema) => format!("{schema}.{}", self.name),
            None => self.name.clone(),
        };
        if self.arguments.is_empty() {
            name
        } else {
            format!("{name}({})", self.arguments)
        }
    }
}

/// SQLite has no stored functions: programs add their own in code.
pub fn available(kind: DriverKind) -> bool {
    !kind.is_sqlite()
}

/// The user's functions and procedures, without those of the server or its extensions.
pub async fn list(driver: &dyn DatabaseDriver) -> Result<Vec<Routine>, DbError> {
    // Each one gives: schema, name, arguments, kind and key.
    let sql = match driver.kind() {
        DriverKind::Sqlite | DriverKind::LibSql => return Ok(Vec::new()),
        // PostgreSQL 10 has `proisagg` instead of `prokind`.
        DriverKind::Postgres => {
            "SELECT n.nspname::text, p.proname::text, pg_get_function_identity_arguments(p.oid),
                    CASE to_jsonb(p)->>'prokind' WHEN 'p' THEN 'procedure' ELSE 'function' END, p.oid::text
             FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname !~ '^pg_(toast|temp)'
               AND COALESCE(to_jsonb(p)->>'prokind', '') <> 'a'
               AND COALESCE(to_jsonb(p)->>'proisagg', '') <> 'true'
               AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d
                               WHERE d.classid = 'pg_catalog.pg_proc'::regclass AND d.objid = p.oid
                                 AND d.deptype = 'e')
             ORDER BY 1, 2, 3"
        }
        DriverKind::MySql => {
            "SELECT NULL, CAST(ROUTINE_NAME AS CHAR), '', LOWER(CAST(ROUTINE_TYPE AS CHAR)), ''
             FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE()
             ORDER BY ROUTINE_NAME, ROUTINE_TYPE"
        }
        DriverKind::SqlServer => {
            "SELECT s.name, o.name, '', CASE o.type WHEN 'P' THEN 'procedure' ELSE 'function' END,
                    CAST(o.object_id AS varchar(20))
             FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
             WHERE o.type IN ('P', 'FN', 'IF', 'TF') AND o.is_ms_shipped = 0
             ORDER BY s.name, o.name"
        }
        DriverKind::Oracle => {
            "SELECT owner, object_name, '', LOWER(object_type), object_type FROM all_objects
             WHERE object_type IN ('FUNCTION', 'PROCEDURE', 'PACKAGE', 'PACKAGE BODY')
               AND (owner = USER OR owner IN (SELECT username FROM all_users WHERE oracle_maintained = 'N'))
             ORDER BY owner, object_name, object_type"
        }
        DriverKind::ClickHouse => {
            "SELECT NULL, name, '', 'function', '' FROM system.functions
             WHERE origin = 'SQLUserDefined' ORDER BY name"
        }
        DriverKind::DuckDb => {
            "SELECT schema_name, function_name, min(array_to_string(parameters, ', ')), 'macro', ''
             FROM duckdb_functions()
             WHERE NOT internal AND database_name = current_database()
               AND function_type IN ('macro', 'table_macro')
             GROUP BY schema_name, function_name ORDER BY schema_name, function_name"
        }
    };
    let rows = rows(driver, sql.to_owned()).await?;
    let mut routines = Vec::with_capacity(rows.len());
    for row in &rows {
        routines.push(Routine {
            schema: Some(text(row, 0)).filter(|schema| !schema.is_empty()),
            name: text(row, 1),
            arguments: text(row, 2),
            kind: text(row, 3),
            key: text(row, 4),
        });
    }
    Ok(routines)
}

/// The SQL that creates `routine`, ready to edit and run.
pub async fn definition(driver: &dyn DatabaseDriver, routine: &Routine) -> Result<String, DbError> {
    let kind = driver.kind();
    let quoted = |value: &str| literal(kind, value).map_err(|error| DbError::InvalidConfig(error.into()));
    let schema = routine.schema.as_deref().unwrap_or_default();
    let name = quoted(&routine.name)?;
    let sql = match kind {
        DriverKind::Sqlite | DriverKind::LibSql => return Err(HIDDEN),
        DriverKind::Postgres => format!("SELECT pg_get_functiondef({}::oid)", quoted(&routine.key)?),
        DriverKind::MySql => format!(
            "SHOW CREATE {} {}",
            if routine.kind == "procedure" {
                "PROCEDURE"
            } else {
                "FUNCTION"
            },
            kind.quote(&routine.name)
        ),
        DriverKind::SqlServer => format!("SELECT OBJECT_DEFINITION(CAST({} AS int))", quoted(&routine.key)?),
        DriverKind::Oracle => format!(
            "SELECT text FROM all_source WHERE owner = {} AND name = {name} AND type = {} ORDER BY line",
            quoted(schema)?,
            quoted(&routine.key)?
        ),
        DriverKind::ClickHouse => format!("SELECT create_query FROM system.functions WHERE name = {name}"),
        DriverKind::DuckDb => format!(
            "SELECT string_agg('(' || array_to_string(parameters, ', ') || ') AS '
                    || CASE function_type WHEN 'table_macro' THEN 'TABLE ' ELSE '' END || macro_definition,
                    ',\n' ORDER BY len(parameters))
             FROM duckdb_functions()
             WHERE NOT internal AND database_name = current_database()
               AND schema_name = {} AND function_name = {name}",
            quoted(schema)?
        ),
    };
    let rows = rows(driver, sql).await?;
    let column = if kind == DriverKind::MySql { 2 } else { 0 };
    let source: String = rows.iter().map(|row| text(row, column)).collect();
    let source = source.trim();
    // The server hides the code of encrypted routines and those of other users.
    if source.is_empty() {
        return Err(HIDDEN);
    }
    Ok(match kind {
        // MySQL's own client would end it at the first `;`.
        DriverKind::MySql if source.contains(';') => format!("DELIMITER $$\n{source} $$\nDELIMITER ;\n"),
        // The code does not say its schema, and running it uses the current one.
        DriverKind::Oracle => format!(
            "-- Schema: {}\nCREATE OR REPLACE {source}\n/\n",
            kind.quote(schema)
        ),
        DriverKind::DuckDb => format!(
            "{}CREATE OR REPLACE MACRO {}.{}{source};\n",
            if routine.arguments.is_empty() {
                ""
            } else {
                NO_DEFAULTS
            },
            kind.quote(schema),
            kind.quote(&routine.name)
        ),
        _ if source.ends_with(';') => format!("{source}\n"),
        _ => format!("{source};\n"),
    })
}

/// Running the code without them would remove them from the macro.
const NO_DEFAULTS: &str =
    "-- DuckDB does not show the default values of parameters. If this macro has any, add them again.\n";

const HIDDEN: DbError =
    DbError::Edit("The server does not show its code. It may be encrypted, or need another permission.");

async fn rows(driver: &dyn DatabaseDriver, sql: String) -> Result<Vec<Row>, DbError> {
    let mut cursor = driver.execute(sql, QueryOptions::new(crate::DEFAULT_PAGE_SIZE));
    let mut rows = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        rows.extend(page.rows);
    }
    Ok(rows)
}

fn text(row: &Row, index: usize) -> String {
    row.get(index)
        .map(|value| value.to_text().into_owned())
        .unwrap_or_default()
}
