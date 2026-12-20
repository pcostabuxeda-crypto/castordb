//! Estimated query plans. The two drivers return a common, pre-order tree.
use crate::{sql, DbError, DriverKind};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Sequential access to a relation, not necessarily a performance issue.
    Scan,
    Index,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub depth: usize,
    pub operation: String,
    pub detail: String,
    pub access: Access,
    pub rows: Option<u64>,
    pub cost: Option<f64>,
}

/// Build the entire command here. The caller cannot supply EXPLAIN options,
/// in particular ANALYZE, or append another statement to the plan request.
pub(crate) fn command(kind: DriverKind, sql: &str) -> Result<String, DbError> {
    // Check before trimming comments. SQLite ends a block at the first */
    // while the editor's cross-dialect lexer treats nested blocks as one.
    if kind == DriverKind::Sqlite
        && sql.contains("/*")
        && sql::tokenize(sql, &mut sql::LexState::Normal)
            .iter()
            .any(|token| {
                token.kind == sql::TokenKind::Comment
                    && sql[token.range.clone()]
                        .strip_prefix("/*")
                        .is_some_and(|body| body.contains("/*"))
            })
    {
        return Err(DbError::InvalidConfig(
            "Remove nested block comments before explaining SQLite queries.".into(),
        ));
    }
    let ranges = sql::split_statements(sql);
    let [range] = ranges.as_slice() else {
        return Err(DbError::InvalidConfig(
            "Select exactly one SQL statement to explain.".into(),
        ));
    };
    let statement = &sql[range.clone()];
    let first = statement
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    if !matches!(
        first.to_ascii_uppercase().as_str(),
        "SELECT" | "WITH" | "VALUES" | "INSERT" | "UPDATE" | "DELETE"
    ) || statement.contains('\0')
    {
        return Err(DbError::InvalidConfig(
            "Explain supports SELECT, WITH, VALUES, INSERT, UPDATE and DELETE.".into(),
        ));
    }
    let prefix = match kind {
        DriverKind::Sqlite => {
            // SQLite can run a batch even through a prepared query. The shared
            // lexer also accepts PostgreSQL dollar quotes.
            // Only allow embedded semicolons when the quoting rules agree.
            if statement.contains(';')
                && (statement.contains(['$', '[', '`', '@', ':']) || statement.contains("/*"))
            {
                return Err(DbError::InvalidConfig(
                    "Cannot verify a single SQLite statement with this quoting and embedded semicolons."
                        .into(),
                ));
            }
            "EXPLAIN QUERY PLAN"
        }
        // PostgreSQL's extended protocol parses exactly one statement.
        DriverKind::Postgres => "EXPLAIN (FORMAT JSON)",
    };
    Ok(format!("{prefix} {statement}"))
}

pub(crate) fn sqlite(rows: Vec<(i64, i64, String)>) -> Vec<Step> {
    let mut depths = HashMap::new();
    rows.into_iter()
        .map(|(id, parent, detail)| {
            let depth = depths.get(&parent).map_or(0, |level: &usize| level + 1);
            depths.insert(id, depth);
            let (operation, rest) = detail.split_once(' ').unwrap_or((&detail, ""));
            let access = match operation {
                "SCAN" | "SEARCH"
                    if detail.contains(" USING ")
                        && (detail.contains("INDEX ") || detail.contains("PRIMARY KEY")) =>
                {
                    Access::Index
                }
                "SCAN" if !rest.starts_with("CONSTANT ROW") && !rest.starts_with("SUBQUERY ") => Access::Scan,
                _ => Access::Other,
            };
            let (operation, rest) = if matches!(operation, "SCAN" | "SEARCH") {
                (operation, rest)
            } else {
                (detail.as_str(), "")
            };
            Step {
                depth,
                operation: operation.into(),
                detail: rest.into(),
                access,
                rows: None,
                cost: None,
            }
        })
        .collect()
}

pub(crate) fn postgres(json: &[u8]) -> Result<Vec<Step>, DbError> {
    let data: Value = serde_json::from_slice(json)
        .map_err(|_| DbError::Internal("Could not decode the PostgreSQL query plan.".into()))?;
    let mut steps = Vec::new();
    visit(&data[0]["Plan"], 0, &mut steps)?;
    Ok(steps)
}

fn visit(node: &Value, depth: usize, steps: &mut Vec<Step>) -> Result<(), DbError> {
    let operation = node["Node Type"]
        .as_str()
        .ok_or_else(|| DbError::Internal("Missing operation in PostgreSQL query plan.".into()))?;
    let access = match operation {
        "Seq Scan" => Access::Scan,
        "Index Scan" | "Index Only Scan" | "Bitmap Index Scan" => Access::Index,
        _ => Access::Other,
    };
    let detail = [
        "Relation Name",
        "Index Name",
        "Index Cond",
        "Hash Cond",
        "Merge Cond",
        "Join Filter",
        "Filter",
    ]
    .iter()
    .filter_map(|&key| node[key].as_str())
    .collect::<Vec<_>>()
    .join("  ·  ");
    steps.push(Step {
        depth,
        operation: operation.to_owned(),
        detail,
        access,
        rows: node["Plan Rows"].as_u64(),
        cost: node["Total Cost"].as_f64(),
    });
    if let Some(children) = node["Plans"].as_array() {
        for child in children {
            visit(child, depth + 1, steps)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_options_and_batches_but_allows_literals() {
        for kind in [DriverKind::Sqlite, DriverKind::Postgres] {
            for sql in [
                "",
                "-- comment",
                "EXPLAIN ANALYZE DELETE FROM t",
                "ANALYZE t",
                "(ANALYZE) SELECT 1",
                "SELECT 1; DELETE FROM t",
                "PRAGMA user_version=1",
            ] {
                assert!(command(kind, sql).is_err(), "{sql}");
            }
            assert!(command(kind, "-- comment\nselect 'it''s; fine'; -- end").is_ok());
        }
        assert!(command(DriverKind::Sqlite, "SELECT 1 /* /* */; DELETE FROM t; /* */ */").is_err());
        assert!(command(DriverKind::Sqlite, "SELECT 1 AS $$a; DELETE FROM t; --$$").is_err());
    }

    #[test]
    fn decodes_nested_estimates_and_invalid_plans() -> Result<(), DbError> {
        let steps = postgres(
            br#"[{"Plan":{"Node Type":"Nested Loop","Total Cost":7.8,"Plans":[
          {"Node Type":"Seq Scan","Relation Name":"orders","Plan Rows":400},
          {"Node Type":"Index Scan","Index Name":"customers_pkey","Index Cond":"(id = customer_id)"}
        ]}}]"#,
        )?;
        assert_eq!(steps[0].cost, Some(7.8));
        assert_eq!(steps[1].rows, Some(400));
        assert_eq!(steps[1].access, Access::Scan);
        assert_eq!(steps[2].depth, 1);
        assert_eq!(steps[2].access, Access::Index);
        assert!(steps[2].detail.contains("customers_pkey"));
        assert!(postgres(b"[]").is_err());
        Ok(())
    }
}
