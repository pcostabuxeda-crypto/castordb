//! Table metadata for a diagram. Each link pairs one referencing column
//! with its target, including the individual parts of composite keys.
use crate::{ColumnInfo, DriverKind, TableRef};
use std::collections::HashMap;

pub mod compare;

#[derive(Debug, Default)]
pub struct Schema {
    pub tables: Vec<Entity>,
    pub links: Vec<Link>,
}

#[derive(Debug)]
pub struct Entity {
    pub table: TableRef,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub table: usize,
    pub column: usize,
}

#[derive(Debug)]
pub struct Link {
    pub from: Endpoint,
    pub to: Endpoint,
}

pub(crate) struct Builder {
    kind: DriverKind,
    schema: Schema,
    indices: HashMap<TableRef, usize>,
    columns: HashMap<(usize, String), usize>,
}

impl Builder {
    pub fn new(kind: DriverKind) -> Self {
        Self {
            kind,
            schema: Schema::default(),
            indices: HashMap::new(),
            columns: HashMap::new(),
        }
    }

    fn key(&self, mut table: TableRef, mut name: String) -> (TableRef, String) {
        if matches!(self.kind, DriverKind::Sqlite | DriverKind::DuckDb) {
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

    pub fn link(&mut self, source: TableRef, column: String, target: TableRef, reference: String) {
        // A missing or inaccessible target must not create a dangling edge.
        if let (Some(from), Some(to)) = (self.endpoint(source, column), self.endpoint(target, reference)) {
            self.schema.links.push(Link { from, to });
        }
    }

    pub fn finish(self) -> Schema {
        self.schema
    }
}
