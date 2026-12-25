//! Directional differences between two visible schema snapshots.
//! A missing table is one change, not one change per column.
use super::{Endpoint, Schema};
use crate::{types::quote_identifier, ColumnInfo, DriverKind, TableRef};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Added,
    Removed,
    Changed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    pub table: String,
    /// Absent for a whole table.
    pub column: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Difference {
    pub fn kind(&self) -> Kind {
        match (&self.before, &self.after) {
            (None, _) => Kind::Added,
            (_, None) => Kind::Removed,
            _ => Kind::Changed,
        }
    }
}

/// How many tables or columns were added, removed or changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
}

impl Counts {
    fn count(&mut self, kind: Kind) {
        match kind {
            Kind::Added => self.added += 1,
            Kind::Removed => self.removed += 1,
            Kind::Changed => self.changed += 1,
        }
    }
}

/// A changed table exists on both sides and has at least one column difference.
/// Columns inside added or removed tables are not counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub tables: Counts,
    pub columns: Counts,
}

pub fn summarize<'a>(differences: impl IntoIterator<Item = &'a Difference>) -> Summary {
    let mut summary = Summary::default();
    let mut changed = BTreeSet::new();
    for d in differences {
        if d.column.is_none() {
            summary.tables.count(d.kind());
        } else {
            summary.columns.count(d.kind());
            changed.insert(&d.table);
        }
    }
    summary.tables.changed = changed.len();
    summary
}

struct Field<'a> {
    info: &'a ColumnInfo,
    references: BTreeSet<String>,
}

impl Field<'_> {
    fn describe(&self) -> String {
        let c = self.info;
        let mut parts = vec![if c.data_type.is_empty() {
            "(untyped)"
        } else {
            &c.data_type
        }];
        if c.primary_key {
            parts.push("PRIMARY KEY");
        }
        parts.push(if c.nullable { "NULL" } else { "NOT NULL" });
        let mut result = parts.join("  ");
        for target in &self.references {
            result.push_str("  → ");
            result.push_str(target);
        }
        result
    }

    fn matches(&self, other: &Self, sqlite: bool) -> bool {
        let left = &self.info.data_type;
        let right = &other.info.data_type;
        (left == right || sqlite && left.eq_ignore_ascii_case(right))
            && self.info.nullable == other.info.nullable
            && self.info.primary_key == other.info.primary_key
            && self.references == other.references
    }
}

struct Table<'a> {
    name: String,
    fields: BTreeMap<String, Field<'a>>,
}

impl Table<'_> {
    fn summary(&self) -> String {
        match self.fields.len() {
            1 => "1 column".into(),
            n => format!("{n} columns"),
        }
    }
}

fn identifier(name: &str) -> String {
    if name.contains(['.', '"']) {
        quote_identifier(name)
    } else {
        name.into()
    }
}

fn qualified(table: &TableRef) -> String {
    let name = identifier(&table.name);
    match &table.schema {
        None => name,
        Some(schema) => format!("{}.{name}", identifier(schema)),
    }
}

fn index(schema: &Schema, kind: DriverKind, sqlite: bool, mixed: bool) -> BTreeMap<String, Table<'_>> {
    let normalize = |name: &str| {
        if sqlite {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        }
    };
    let key = |table: &TableRef| {
        let name = qualified(table);
        let dbo = kind == DriverKind::SqlServer && table.schema.as_deref() == Some("dbo");
        let duck_main = kind == DriverKind::DuckDb && table.schema.as_deref() == Some("main");
        if matches!(kind, DriverKind::MySql | DriverKind::ClickHouse)
            || (mixed && (kind.is_sqlite() || duck_main || dbo))
        {
            format!("public.{}", identifier(&table.name))
        } else {
            normalize(&name)
        }
    };
    let endpoint = |e: Endpoint| {
        let table = schema.tables.get(e.table)?;
        let column = table.columns.get(e.column)?;
        Some((key(&table.table), normalize(&column.name)))
    };
    let mut tables = BTreeMap::new();
    for entity in &schema.tables {
        let fields = entity
            .columns
            .iter()
            .map(|info| {
                (
                    normalize(&info.name),
                    Field {
                        info,
                        references: BTreeSet::new(),
                    },
                )
            })
            .collect();
        tables.insert(
            key(&entity.table),
            Table {
                name: qualified(&entity.table),
                fields,
            },
        );
    }
    // Endpoint numbers are local to a single snapshot. Resolve both sides by
    // name before comparing, even when the table ordering happens to match.
    for link in &schema.links {
        if let (Some((table, column)), Some((target, field))) = (endpoint(link.from), endpoint(link.to)) {
            if let Some(source) = tables.get_mut(&table).and_then(|t| t.fields.get_mut(&column)) {
                source
                    .references
                    .insert(format!("{target}.{}", identifier(&field)));
            }
        }
    }
    tables
}

fn pairs<'a, T>(
    a: &'a BTreeMap<String, T>,
    b: &'a BTreeMap<String, T>,
) -> impl Iterator<Item = (Option<&'a T>, Option<&'a T>)> {
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(move |key| (a.get(key), b.get(key)))
}

/// Match the selected MySQL database, SQLite main and SQL Server dbo to PostgreSQL
/// public. Preserve
/// PostgreSQL identifier case and compare the engines' actual type names.
pub fn compare(before: (&Schema, DriverKind), after: (&Schema, DriverKind)) -> Vec<Difference> {
    let sqlite = before.1.is_sqlite() && after.1.is_sqlite();
    let mixed = !sqlite && before.1 != after.1;
    let left = index(before.0, before.1, sqlite, mixed);
    let right = index(after.0, after.1, sqlite, mixed);
    let mut changes = Vec::new();
    for (a, b) in pairs(&left, &right) {
        let (Some(a), Some(b)) = (a, b) else {
            if let Some(table) = a.or(b) {
                changes.push(Difference {
                    table: table.name.clone(),
                    column: None,
                    before: a.map(Table::summary),
                    after: b.map(Table::summary),
                });
            }
            continue;
        };
        for (old, new) in pairs(&a.fields, &b.fields) {
            if old.zip(new).is_some_and(|(x, y)| x.matches(y, sqlite)) {
                continue;
            }
            changes.push(Difference {
                table: b.name.clone(),
                column: new.or(old).map(|field| field.info.name.clone()),
                before: old.map(Field::describe),
                after: new.map(Field::describe),
            });
        }
    }
    changes
}

#[cfg(test)]
mod tests;
