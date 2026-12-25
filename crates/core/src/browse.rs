//! Build a preview from explorer metadata only. Never wrap or replay editor SQL.

use crate::{ColumnMeta, DriverKind, TableRef, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Operator {
    #[default]
    Contains,
    Equal,
    Different,
    Less,
    AtMost,
    Greater,
    AtLeast,
    IsNull,
    NotNull,
}

impl std::fmt::Display for Operator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

impl Operator {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => "Contains",
            Self::Equal => "=",
            Self::Different => "<>",
            Self::Less => "<",
            Self::AtMost => "<=",
            Self::Greater => ">",
            Self::AtLeast => ">=",
            Self::IsNull => "IS NULL",
            Self::NotNull => "IS NOT NULL",
        }
    }

    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::NotNull)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Browse {
    /// The exact row to show, from a foreign key. Combines with the other filters.
    pub key: Vec<(String, Value)>,
    pub search: String,
    pub column: Option<usize>,
    pub operator: Operator,
    pub value: String,
    pub sort: Option<Sort>,
}

impl Browse {
    pub fn cycle_sort(&mut self, column: usize) {
        self.sort = match self.sort.filter(|s| s.column == column) {
            None => Some(Sort {
                column,
                descending: false,
            }),
            Some(Sort {
                descending: false, ..
            }) => Some(Sort {
                column,
                descending: true,
            }),
            Some(_) => None,
        };
    }

    pub fn filtered(&self) -> bool {
        !self.key.is_empty() || self.column.is_some() || !self.search.is_empty()
    }

    pub fn sql(
        &self,
        table: &TableRef,
        kind: DriverKind,
        columns: &[ColumnMeta],
    ) -> Result<String, &'static str> {
        let name = |i: usize| {
            columns
                .get(i)
                .map(|c| kind.quote(&c.name))
                .ok_or("Column no longer available")
        };
        let contains = |field: &str, value: &str| {
            let function = match kind {
                DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb => "instr",
                DriverKind::Postgres => "strpos",
                DriverKind::MySql => {
                    return format!(
                        "instr(lower(CAST({field} AS CHAR CHARACTER SET utf8mb4)), lower({value})) > 0"
                    )
                }
                DriverKind::ClickHouse => {
                    return format!("positionCaseInsensitiveUTF8(toString({field}), {value}) > 0")
                }
                // Every type but LONG and XMLTYPE converts to CLOB, also long text.
                DriverKind::Oracle => return format!("INSTR(LOWER(TO_CLOB({field})), LOWER({value})) > 0"),
                DriverKind::SqlServer => {
                    return format!("CHARINDEX(lower({value}), lower(CAST({field} AS NVARCHAR(MAX)))) > 0")
                }
            };
            format!("{function}(lower(CAST({field} AS TEXT)), lower({value})) > 0")
        };
        let mut sql = format!("SELECT * FROM {}", table.sql_name_for(kind));
        let mut predicates = Vec::new();
        for (column, value) in &self.key {
            // Plain equality compares like the foreign key: with the column's type and collation.
            let value =
                crate::edits::encode(kind, value).map_err(|_| "This key value cannot be used to filter")?;
            predicates.push(format!("{} = {value}", kind.quote(column)));
        }
        if let Some(i) = self.column {
            let field = name(i)?;
            let op = self.operator;
            predicates.push(if !op.needs_value() {
                format!("{field} {}", op.label())
            } else {
                let value = literal(kind, &self.value)?;
                if op == Operator::Contains {
                    contains(&field, &value)
                } else {
                    format!("{field} {} {value}", op.label())
                }
            });
        }
        if !self.search.is_empty() {
            let value = literal(kind, &self.search)?;
            let terms = columns
                .iter()
                .map(|column| contains(&kind.quote(&column.name), &value))
                .collect::<Vec<_>>();
            if terms.is_empty() {
                return Err("No columns to search");
            }
            predicates.push(format!("({})", terms.join("\n    OR ")));
        }
        if !predicates.is_empty() {
            sql.push_str("\nWHERE ");
            sql.push_str(&predicates.join("\n  AND "));
        }
        if let Some(sort) = self.sort {
            let direction = if sort.descending { "DESC" } else { "ASC" };
            sql.push_str(&format!("\nORDER BY {} {direction}", name(sort.column)?));
        }
        TableRef::append_window(&mut sql, kind);
        Ok(sql)
    }
}

// Preview SQL is also shown in the editor. Use explicit PostgreSQL escape
// strings so interpretation does not depend on standard_conforming_strings.
pub(crate) fn literal(kind: DriverKind, input: &str) -> Result<String, &'static str> {
    if input.contains('\0') {
        return Err("Filter values cannot contain NUL");
    }
    let quoted = input.replace('\'', "''");
    Ok(match kind {
        // Hex avoids dependence on the server's NO_BACKSLASH_ESCAPES mode.
        DriverKind::MySql => format!(
            "CONVERT(X'{}' USING utf8mb4)",
            &crate::types::hex(input.as_bytes())[2..]
        ),
        DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb | DriverKind::Oracle => {
            format!("'{quoted}'")
        }
        // In T-SQL a backslash before a line break removes both, so split the text there.
        DriverKind::SqlServer if quoted.contains("\\\n") || quoted.contains("\\\r\n") => format!(
            "(CAST(N'' AS nvarchar(max)) + N'{}')",
            quoted
                .replace("\\\n", "\\' + N'\n")
                .replace("\\\r\n", "\\' + N'\r\n")
        ),
        // T-SQL has no other backslash escapes; N keeps non-Latin text intact.
        DriverKind::SqlServer => format!("N'{quoted}'"),
        DriverKind::ClickHouse => format!("'{}'", quoted.replace('\\', "\\\\")),
        DriverKind::Postgres => format!("E'{}'", quoted.replace('\\', "\\\\")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_and_literals_stay_quoted() {
        let table = TableRef {
            schema: Some("order".into()),
            name: "a\"b".into(),
        };
        let columns = [ColumnMeta {
            name: "a\"bc".into(),
            type_name: "TEXT".into(),
        }];
        let mut view = Browse {
            search: "O'Neil\\%_".into(),
            ..Browse::default()
        };
        view.cycle_sort(0);
        let pg = view.sql(&table, DriverKind::Postgres, &columns).unwrap();
        assert_eq!(
            pg,
            r#"SELECT * FROM "order"."a""b"
WHERE (strpos(lower(CAST("a""bc" AS TEXT)), lower(E'O''Neil\\%_')) > 0)
ORDER BY "a""bc" ASC"#
        );
        view.cycle_sort(0);
        assert!(view
            .sql(&table, DriverKind::Sqlite, &columns)
            .unwrap()
            .ends_with(" DESC"));
        view.cycle_sort(0);
        assert!(view.sort.is_none());
        view.search.push('\0');
        assert!(view.sql(&table, DriverKind::Postgres, &columns).is_err());
    }

    #[test]
    fn keys_filter_every_part_in_each_dialect() {
        let table = TableRef {
            schema: Some("crm".into()),
            name: "shops".into(),
        };
        let mut view = Browse {
            key: vec![
                ("id".into(), Value::Int(7)),
                ("co\"de".into(), Value::Text("a'\\b".into())),
                ("raw".into(), Value::Bytes(vec![0xff])),
            ],
            ..Browse::default()
        };
        assert!(view.filtered());
        for (kind, expected) in [
            (
                DriverKind::Sqlite,
                r#""id" = 7 AND "co""de" = 'a''\b' AND "raw" = X'ff'"#,
            ),
            (
                DriverKind::DuckDb,
                r#""id" = 7 AND "co""de" = 'a''\b' AND "raw" = from_hex('ff')"#,
            ),
            (
                DriverKind::Postgres,
                r#""id" = 7 AND "co""de" = E'a''\\b' AND "raw" = decode('ff', 'hex')"#,
            ),
            (
                DriverKind::MySql,
                "`id` = 7 AND `co\"de` = CONVERT(X'61275c62' USING utf8mb4) AND `raw` = X'ff'",
            ),
            (
                DriverKind::SqlServer,
                r#"[id] = 7 AND [co"de] = N'a''\b' AND [raw] = 0xff"#,
            ),
            (
                DriverKind::ClickHouse,
                r#""id" = 7 AND "co""de" = 'a''\\b' AND "raw" = unhex('ff')"#,
            ),
            (
                DriverKind::Oracle,
                r#""id" = 7 AND "co""de" = 'a''\b' AND "raw" = HEXTORAW('ff')"#,
            ),
        ] {
            let sql = view.sql(&table, kind, &[]).unwrap().replace("\n  AND ", " AND ");
            assert!(sql.contains(&format!("WHERE {expected}")), "{sql}");
        }
        view.key[0].1 = Value::Float(f64::NAN);
        assert!(view.sql(&table, DriverKind::Postgres, &[]).is_err());
    }
}
