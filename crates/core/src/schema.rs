//! Table metadata for a diagram. Each link pairs one referencing column
//! with its target, including the individual parts of composite keys.
use crate::{ColumnInfo, DriverKind, TableRef, Value};
use std::collections::HashMap;

pub mod compare;

#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub tables: Vec<Entity>,
    pub links: Vec<Link>,
    /// The same links grouped by foreign key, so composite keys stay whole.
    /// Keys with a missing or inaccessible part are left out.
    pub keys: Vec<Vec<Link>>,
}

/// The row a foreign key value points to.
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub table: TableRef,
    /// Every referenced column with the value it must have.
    pub key: Vec<(String, Value)>,
}

impl Reference {
    /// SQL references nothing when any part of the key is NULL.
    pub fn is_null(&self) -> bool {
        self.key.iter().any(|(_, value)| value.is_null())
    }
}

impl Schema {
    /// Follows every foreign key of `table` that includes `column`.
    /// `value` returns the row's value for a column of `table`.
    pub fn references(
        &self,
        table: &TableRef,
        column: &str,
        value: impl Fn(&str) -> Option<Value>,
    ) -> Vec<Reference> {
        let name = |end: Endpoint| self.tables[end.table].columns[end.column].name.as_str();
        let mut found = Vec::new();
        for key in &self.keys {
            let Some(link) = key
                .iter()
                .find(|link| self.tables[link.from.table].table == *table && name(link.from) == column)
            else {
                continue;
            };
            let values = key
                .iter()
                .map(|link| Some((name(link.to).to_owned(), value(name(link.from))?)))
                .collect::<Option<Vec<_>>>();
            if let Some(key) = values {
                let reference = Reference {
                    table: self.tables[link.to.table].table.clone(),
                    key,
                };
                // Two constraints can declare the same key.
                if !found.contains(&reference) {
                    found.push(reference);
                }
            }
        }
        found
    }
}

#[derive(Debug, Clone)]
pub struct Entity {
    pub table: TableRef,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub table: usize,
    pub column: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub from: Endpoint,
    pub to: Endpoint,
}

pub(crate) struct Builder {
    kind: DriverKind,
    schema: Schema,
    indices: HashMap<TableRef, usize>,
    columns: HashMap<(usize, String), usize>,
    constraints: HashMap<(TableRef, String), usize>,
    /// `None` once a part of the key is missing.
    keys: Vec<Option<Vec<Link>>>,
}

impl Builder {
    pub fn new(kind: DriverKind) -> Self {
        Self {
            kind,
            schema: Schema::default(),
            indices: HashMap::new(),
            columns: HashMap::new(),
            constraints: HashMap::new(),
            keys: Vec::new(),
        }
    }

    fn key(&self, mut table: TableRef, mut name: String) -> (TableRef, String) {
        if self.kind.is_sqlite() || self.kind == DriverKind::DuckDb {
            table.name.make_ascii_lowercase();
            name.make_ascii_lowercase();
        }
        (table, name)
    }

    pub fn column(&mut self, table: TableRef, info: ColumnInfo) {
        let (key, name) = self.key(table.clone(), info.name.clone());
        let index = *self.indices.entry(key).or_insert_with(|| {
            self.schema.tables.push(Entity {
                table,
                columns: Vec::new(),
            });
            self.schema.tables.len() - 1
        });
        let columns = &mut self.schema.tables[index].columns;
        self.columns.insert((index, name), columns.len());
        columns.push(info);
    }

    fn endpoint(&self, table: TableRef, column: String) -> Option<Endpoint> {
        let (key, name) = self.key(table, column);
        let table = *self.indices.get(&key)?;
        let column = *self.columns.get(&(table, name))?;
        Some(Endpoint { table, column })
    }

    /// Adds one column pair of a foreign key. `constraint` identifies the key within `source`.
    pub fn link(
        &mut self,
        constraint: String,
        source: TableRef,
        column: String,
        target: TableRef,
        reference: String,
    ) {
        let from = self.endpoint(source.clone(), column);
        let to = self.endpoint(target, reference);
        let index = *self.constraints.entry((source, constraint)).or_insert_with(|| {
            self.keys.push(Some(Vec::new()));
            self.keys.len() - 1
        });
        // A missing or inaccessible target must not create a dangling edge.
        if let (Some(from), Some(to)) = (from, to) {
            let link = Link { from, to };
            self.schema.links.push(link);
            if let Some(key) = &mut self.keys[index] {
                key.push(link);
            }
        } else {
            self.keys[index] = None;
        }
    }

    pub fn finish(mut self) -> Schema {
        self.schema.keys = self.keys.into_iter().flatten().collect();
        self.schema
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(schema: &str, name: &str) -> TableRef {
        TableRef {
            schema: Some(schema.into()),
            name: name.into(),
        }
    }

    fn builder() -> Builder {
        let mut builder = Builder::new(DriverKind::Postgres);
        for (table, columns) in [
            (
                table("sales", "orders"),
                ["shop", "region", "old_shop", "old_region"],
            ),
            (table("crm", "shops"), ["id", "region", "name", "notes"]),
        ] {
            for name in columns {
                builder.column(
                    table.clone(),
                    ColumnInfo {
                        name: name.into(),
                        data_type: "int".into(),
                        nullable: true,
                        primary_key: false,
                    },
                );
            }
        }
        builder
    }

    fn link(builder: &mut Builder, constraint: &str, column: &str, reference: &str) {
        builder.link(
            constraint.into(),
            table("sales", "orders"),
            column.into(),
            table("crm", "shops"),
            reference.into(),
        );
    }

    #[test]
    fn composite_keys_between_the_same_tables_stay_separate() {
        let mut b = builder();
        link(&mut b, "current", "shop", "id");
        link(&mut b, "old", "old_shop", "id");
        link(&mut b, "current", "region", "region");
        link(&mut b, "old", "old_region", "region");
        // The same key declared twice is offered once.
        link(&mut b, "copy", "shop", "id");
        link(&mut b, "copy", "region", "region");
        let schema = b.finish();
        let value = |name: &str| {
            Some(match name {
                "shop" => Value::Int(7),
                "region" => Value::Int(2),
                "old_shop" => Value::Int(5),
                _ => Value::Null,
            })
        };
        let orders = table("sales", "orders");
        let found = schema.references(&orders, "region", value);
        assert_eq!(
            found,
            [Reference {
                table: table("crm", "shops"),
                key: vec![("id".into(), Value::Int(7)), ("region".into(), Value::Int(2))],
            }]
        );
        assert!(!found[0].is_null());
        // One NULL part is enough to reference nothing.
        assert!(schema.references(&orders, "old_shop", value)[0].is_null());
        // The same table name in another schema, plain columns and missing values.
        assert!(schema
            .references(&table("crm", "orders"), "shop", value)
            .is_empty());
        assert!(schema.references(&table("crm", "shops"), "id", value).is_empty());
        assert!(schema.references(&orders, "shop", |_| None).is_empty());
    }

    #[test]
    fn keys_with_an_inaccessible_part_are_not_followed() {
        let mut b = builder();
        link(&mut b, "partial", "shop", "id");
        link(&mut b, "partial", "region", "hidden");
        let schema = b.finish();
        assert_eq!(schema.links.len(), 1);
        assert!(schema.keys.is_empty());
    }
}
