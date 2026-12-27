//! Directional differences between two visible schema snapshots.
//! A missing table is one change, not one change per column.
use super::{Endpoint, Entity, Schema};
use crate::{types::quote_identifier, ColumnInfo, DriverKind, TableRef};
use std::collections::{BTreeMap, BTreeSet};

pub mod script;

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
    /// Its place in [`Schema::tables`].
    at: usize,
    entity: &'a Entity,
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

/// How to pair the names of two databases.
struct Names {
    kind: DriverKind,
    /// Capitals do not count.
    fold: bool,
    mixed: bool,
    /// The schema that tables are usually in, which every engine calls differently.
    home: Option<String>,
}

impl Names {
    fn new(schema: &Schema, kind: DriverKind, before: DriverKind, after: DriverKind) -> Self {
        let sqlite = before.is_sqlite() && after.is_sqlite();
        let mixed = !sqlite && before != after;
        // Oracle writes plain names in capitals, and the others mostly do not.
        let oracle = mixed && [before, after].contains(&DriverKind::Oracle);
        Self {
            kind,
            fold: sqlite || oracle,
            mixed,
            home: match kind {
                DriverKind::Postgres => Some("public".into()),
                DriverKind::SqlServer => Some("dbo".into()),
                DriverKind::DuckDb => Some("main".into()),
                // Each user has one, so it only counts when there are no others.
                DriverKind::Oracle => {
                    let mut owners = schema.tables.iter().map(|entity| &entity.table.schema);
                    let first = owners.next().cloned().flatten();
                    first.filter(|first| owners.all(|owner| owner.as_ref() == Some(first)))
                }
                _ => None,
            },
        }
    }

    fn name(&self, name: &str) -> String {
        if self.fold {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        }
    }

    fn table(&self, table: &TableRef) -> String {
        let usual = match self.kind {
            DriverKind::MySql | DriverKind::ClickHouse => true,
            DriverKind::Sqlite | DriverKind::LibSql => self.mixed,
            DriverKind::DuckDb | DriverKind::SqlServer => self.mixed && table.schema == self.home,
            DriverKind::Oracle => table.schema == self.home,
            DriverKind::Postgres => false,
        };
        if usual {
            self.name(&format!("public.{}", identifier(&table.name)))
        } else {
            self.name(&qualified(table))
        }
    }
}

fn index<'a>(schema: &'a Schema, names: &Names) -> BTreeMap<String, Table<'a>> {
    let endpoint = |e: Endpoint| {
        let table = schema.tables.get(e.table)?;
        let column = table.columns.get(e.column)?;
        Some((names.table(&table.table), names.name(&column.name)))
    };
    let mut tables = BTreeMap::new();
    for (at, entity) in schema.tables.iter().enumerate() {
        let fields = entity
            .columns
            .iter()
            .map(|info| {
                (
                    names.name(&info.name),
                    Field {
                        info,
                        references: BTreeSet::new(),
                    },
                )
            })
            .collect();
        tables.insert(
            names.table(&entity.table),
            Table {
                at,
                entity,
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

/// Match the selected MySQL database, SQLite main, SQL Server dbo and the only
/// schema of Oracle to PostgreSQL public. Preserve
/// PostgreSQL identifier case and compare the engines' actual type names.
pub fn compare(before: (&Schema, DriverKind), after: (&Schema, DriverKind)) -> Vec<Difference> {
    let sqlite = before.1.is_sqlite() && after.1.is_sqlite();
    let left = index(before.0, &Names::new(before.0, before.1, before.1, after.1));
    let right = index(after.0, &Names::new(after.0, after.1, before.1, after.1));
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
