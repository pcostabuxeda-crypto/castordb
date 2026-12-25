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
    let statement = sql::single_statement(kind, sql)?;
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
        // The driver turns on SHOWPLAN_ALL for the batch instead of a prefix.
        DriverKind::SqlServer => return Ok(statement.to_owned()),
        DriverKind::Sqlite | DriverKind::LibSql => "EXPLAIN QUERY PLAN",
        // PostgreSQL's extended protocol parses exactly one statement.
        DriverKind::DuckDb | DriverKind::Postgres => "EXPLAIN (FORMAT JSON)",
        // The prepared protocol accepts one statement, and the session is read-only.
        DriverKind::MySql => "EXPLAIN FORMAT=JSON",
        // The driver reads the estimates back from PLAN_TABLE.
        DriverKind::Oracle => "EXPLAIN PLAN SET STATEMENT_ID = 'CASTORDB' FOR",
        DriverKind::ClickHouse => "EXPLAIN json = 1, indexes = 1",
    };
    Ok(format!("{prefix} {statement}"))
}

pub(crate) fn duckdb(json: &str) -> Result<Vec<Step>, DbError> {
    fn visit(node: &Value, depth: usize, steps: &mut Vec<Step>) -> Result<(), DbError> {
        let operation = node["name"]
            .as_str()
            .ok_or_else(|| DbError::InvalidConfig("Missing DuckDB plan operator.".into()))?
            .trim()
            .to_owned();
        let info = &node["extra_info"];
        let estimate = &info["Estimated Cardinality"];
        let rows = estimate.as_u64().or_else(|| estimate.as_str()?.parse().ok());
        let access = match info["Type"].as_str() {
            Some("Index Scan") => Access::Index,
            Some("Sequential Scan") => Access::Scan,
            _ if operation == "SEQ_SCAN" => Access::Scan,
            _ => Access::Other,
        };
        let detail = info
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| *key != "Estimated Cardinality")
            .map(|(key, v)| {
                format!(
                    "{key}: {}",
                    v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        steps.push(Step {
            operation,
            detail,
            depth,
            access,
            rows,
            cost: None,
        });
        if let Some(children) = node["children"].as_array() {
            for child in children {
                visit(child, depth + 1, steps)?;
            }
        }
        Ok(())
    }
    let roots: Vec<Value> = serde_json::from_str(json)
        .map_err(|e| DbError::InvalidConfig(format!("Invalid DuckDB plan: {e}")))?;
    let mut steps = Vec::new();
    for root in roots {
        visit(&root, 0, &mut steps)?;
    }
    if steps.is_empty() {
        return Err(DbError::InvalidConfig("DuckDB returned an empty plan.".into()));
    }
    Ok(steps)
}

/// ClickHouse estimates neither rows nor cost, but says how much of the table
/// each index leaves to read.
pub(crate) fn clickhouse(json: &str) -> Result<Vec<Step>, DbError> {
    fn visit(node: &Value, depth: usize, steps: &mut Vec<Step>) {
        let operation = node["Node Type"].as_str().unwrap_or("Step").to_owned();
        let mut access = if operation.starts_with("ReadFrom") {
            Access::Scan
        } else {
            Access::Other
        };
        let mut detail = vec![node["Description"].as_str().unwrap_or_default().to_owned()];
        for index in node["Indexes"].as_array().into_iter().flatten() {
            let count = |key: &str| index[key].as_u64();
            let (Some(selected), Some(initial)) = (count("Selected Granules"), count("Initial Granules"))
            else {
                continue;
            };
            if selected < initial {
                access = Access::Index;
            }
            let kind = index["Type"].as_str().unwrap_or("Index");
            let name = index["Name"]
                .as_str()
                .map_or(String::new(), |name| format!(" {name}"));
            detail.push(format!("{kind}{name}: {selected}/{initial} granules"));
        }
        detail.retain(|part| !part.is_empty());
        steps.push(Step {
            depth,
            operation,
            detail: detail.join(" · "),
            access,
            rows: None,
            cost: None,
        });
        for child in node["Plans"].as_array().into_iter().flatten() {
            visit(child, depth + 1, steps);
        }
    }
    let roots: Vec<Value> = serde_json::from_str(json)
        .map_err(|e| DbError::InvalidConfig(format!("Invalid ClickHouse plan: {e}")))?;
    let mut steps = Vec::new();
    for root in &roots {
        visit(&root["Plan"], 0, &mut steps);
    }
    Ok(steps)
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

/// One row of SQL Server's `SET SHOWPLAN_ALL ON` output. Statement rows have
/// no physical operator: their `operation` is the statement type.
pub(crate) struct ShowplanRow {
    pub node: i64,
    pub parent: i64,
    pub operation: String,
    pub detail: String,
    pub rows: Option<f64>,
    pub cost: Option<f64>,
}

/// Rows arrive parent first; `Parent` points at another row's `NodeId`.
pub(crate) fn sql_server(rows: Vec<ShowplanRow>) -> Vec<Step> {
    let mut depths = HashMap::new();
    rows.into_iter()
        .map(|row| {
            let depth = depths.get(&row.parent).map_or(0, |level: &usize| level + 1);
            depths.insert(row.node, depth);
            let access = if row.operation.contains("Seek") || row.operation.ends_with("Lookup") {
                Access::Index
            } else if row.operation.ends_with("Scan") {
                Access::Scan
            } else {
                Access::Other
            };
            Step {
                depth,
                // StmtText draws its own tree prefix ("  |--"); the depth already says it.
                detail: row.detail.trim_start_matches([' ', '|', '-']).to_owned(),
                operation: row.operation,
                access,
                rows: row.rows.map(|rows| rows.round() as u64),
                cost: row.cost,
            }
        })
        .collect()
}

/// One row of Oracle's `PLAN_TABLE`.
pub(crate) struct PlanRow {
    pub id: i64,
    pub parent: Option<i64>,
    pub operation: String,
    pub detail: String,
    pub rows: Option<u64>,
    pub cost: Option<f64>,
}

/// Rows arrive parent first, as in `PLAN_TABLE` order.
pub(crate) fn oracle(rows: Vec<PlanRow>) -> Vec<Step> {
    let mut depths = HashMap::new();
    rows.into_iter()
        .map(|row| {
            let depth = row
                .parent
                .and_then(|parent| depths.get(&parent))
                .map_or(0, |level: &usize| level + 1);
            depths.insert(row.id, depth);
            let access = if row.operation.starts_with("INDEX") || row.operation.contains("BY INDEX ROWID") {
                Access::Index
            } else if row.operation.starts_with("TABLE ACCESS") && row.operation.ends_with("FULL") {
                Access::Scan
            } else {
                Access::Other
            };
            Step {
                depth,
                operation: row.operation,
                detail: row.detail,
                access,
                rows: row.rows,
                cost: row.cost,
            }
        })
        .collect()
}

/// MySQL and MariaDB both nest tables under operation objects; walk them generically.
pub(crate) fn mysql(json: &str) -> Result<Vec<Step>, DbError> {
    let data: Value = serde_json::from_str(json)
        .map_err(|_| DbError::Internal("Could not decode the MySQL query plan.".into()))?;
    let block = data
        .get("query_block")
        .ok_or_else(|| DbError::Internal("Missing query block in MySQL query plan.".into()))?;
    let mut steps = Vec::new();
    mysql_node("query_block", block, 0, &mut steps);
    Ok(steps)
}

fn mysql_node(key: &str, node: &Value, depth: usize, steps: &mut Vec<Step>) {
    // An operation wraps an object or an array of them: one step, children below it.
    let operation = matches!(
        key,
        "nested_loop"
            | "ordering_operation"
            | "grouping_operation"
            | "duplicates_removal"
            | "union_result"
            | "materialized_from_subquery"
            | "filesort"
            | "temporary_table"
            | "windowing"
    );
    let depth = if operation {
        steps.push(Step {
            depth,
            operation: key.replace('_', " "),
            detail: String::new(),
            access: Access::Other,
            rows: None,
            cost: None,
        });
        depth + 1
    } else {
        depth
    };
    if let Some(array) = node.as_array() {
        for item in array {
            mysql_node("", item, depth, steps);
        }
        return;
    }
    let Some(object) = node.as_object() else {
        return;
    };
    let number = |value: &Value| value.as_f64().or_else(|| value.as_str()?.parse().ok());
    let child_depth = if let Some(table) = object.get("table_name").and_then(Value::as_str) {
        let access_type = object.get("access_type").and_then(Value::as_str).unwrap_or("");
        let access = match access_type {
            "ALL" => Access::Scan,
            "" => Access::Other,
            _ if object.contains_key("key") => Access::Index,
            "const" | "system" | "eq_ref" | "ref" | "range" | "index" | "ref_or_null" | "index_merge" => {
                Access::Index
            }
            _ => Access::Other,
        };
        let detail = [
            Some(table),
            object.get("key").and_then(Value::as_str),
            object.get("attached_condition").and_then(Value::as_str),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");
        let rows = object
            .get("rows_examined_per_scan")
            .or_else(|| object.get("rows"))
            .and_then(number);
        steps.push(Step {
            depth,
            operation: if access_type.is_empty() {
                "table".into()
            } else {
                format!("{access_type} access")
            },
            detail,
            access,
            rows: rows.map(|rows| rows as u64),
            cost: object
                .get("cost_info")
                .and_then(|cost| cost.get("prefix_cost"))
                .and_then(number),
        });
        depth + 1
    } else {
        depth
    };
    for (child_key, child) in object {
        if child.is_object() || child.is_array() {
            mysql_node(child_key, child, child_depth, steps);
        }
    }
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

    #[test]
    fn decodes_sql_server_showplan_rows() {
        let row = |node, parent, operation: &str, detail: &str| ShowplanRow {
            node,
            parent,
            operation: operation.into(),
            detail: detail.into(),
            rows: Some(1.4),
            cost: Some(0.5),
        };
        let steps = sql_server(vec![
            row(1, 0, "SELECT", "SELECT * FROM t WHERE id = 1"),
            row(2, 1, "Nested Loops", "  |--Nested Loops(Inner Join)"),
            row(
                3,
                2,
                "Clustered Index Seek",
                "       |--Clustered Index Seek(OBJECT:([t]))",
            ),
            row(4, 2, "Table Scan", "       |--Table Scan(OBJECT:([u]))"),
        ]);
        let shape: Vec<_> = steps.iter().map(|s| (s.depth, s.access)).collect();
        assert_eq!(
            shape,
            [
                (0, Access::Other),
                (1, Access::Other),
                (2, Access::Index),
                (2, Access::Scan)
            ]
        );
        assert_eq!(steps[2].detail, "Clustered Index Seek(OBJECT:([t]))");
        assert_eq!(steps[0].rows, Some(1));
    }

    #[test]
    fn decodes_mysql_and_mariadb_plans() -> Result<(), DbError> {
        let mysql8 = r#"{"query_block":{"select_id":1,"cost_info":{"query_cost":"5.20"},
          "nested_loop":[
            {"table":{"table_name":"c","access_type":"ALL","rows_examined_per_scan":12,
                      "cost_info":{"prefix_cost":"1.45"},"attached_condition":"(c.country = 'Ireland')"}},
            {"table":{"table_name":"o","access_type":"ref","key":"customer_id","rows_examined_per_scan":3,
                      "cost_info":{"prefix_cost":"5.20"}}}]}}"#;
        let steps = mysql(mysql8)?;
        assert_eq!(steps[0].operation, "nested loop");
        assert_eq!(
            (steps[1].depth, steps[1].access, steps[1].rows),
            (1, Access::Scan, Some(12))
        );
        assert!(steps[1].detail.contains("Ireland"));
        assert_eq!(
            (steps[2].access, steps[2].cost),
            (Access::Index, Some(5.2)),
            "{steps:?}"
        );
        assert!(steps[2].detail.contains("customer_id"));

        let mariadb = r#"{"query_block":{"select_id":1,"table":{"table_name":"t","access_type":"const",
          "possible_keys":["PRIMARY"],"key":"PRIMARY","rows":1,"filtered":100}}}"#;
        let steps = mysql(mariadb)?;
        assert_eq!(steps.len(), 1);
        assert_eq!(
            (steps[0].access, steps[0].rows, steps[0].depth),
            (Access::Index, Some(1), 0)
        );
        assert!(mysql("{}").is_err() && mysql("nope").is_err());
        Ok(())
    }
}
