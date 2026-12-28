//! The SQL that creates or changes one table, from a description of what it
//! should have. Every engine changes only what it can change without copying
//! the rows to another table.
use crate::engine::{EngineHandle, Request};
use crate::structure::{self, Item, Structure};
use crate::{ColumnInfo, DbError, DriverKind, TableInfo, TableKind, TableRef};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Column {
    /// What the database has now; `None` for a column to add.
    pub original: Option<Original>,
    pub name: String,
    /// The type as SQL, such as `varchar(20)`.
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    /// An SQL expression. Only for new columns.
    pub default: String,
    /// The table and column that a new foreign key points to.
    pub references: Option<(TableRef, String)>,
    /// Drop it, or do not add it. Its place stays, because indexes point to it.
    pub dropped: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Original {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    primary_key: bool,
    /// The rest of its definition, which MySQL forgets unless it is repeated.
    rest: String,
}

/// An index to add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    pub name: String,
    pub unique: bool,
    /// Positions in [`Design::columns`].
    pub columns: Vec<usize>,
}

/// A key or index that the table has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    pub item: Item,
    pub dropped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Design {
    kind: DriverKind,
    /// The table to change; `None` to create one.
    table: Option<TableRef>,
    pub schema: Option<String>,
    pub name: String,
    pub columns: Vec<Column>,
    pub keys: Vec<Existing>,
    pub indexes: Vec<Existing>,
    pub new_indexes: Vec<Index>,
}

impl Design {
    /// An empty table with a numbered `id`.
    pub fn create(kind: DriverKind, schema: Option<String>) -> Self {
        let id = Column {
            name: "id".into(),
            data_type: types(kind)[0].into(),
            primary_key: true,
            ..Column::default()
        };
        Self {
            kind,
            table: None,
            schema,
            name: String::new(),
            columns: vec![id],
            keys: Vec::new(),
            indexes: Vec::new(),
            new_indexes: Vec::new(),
        }
    }

    pub fn modify(kind: DriverKind, table: TableRef, columns: &[ColumnInfo], structure: &Structure) -> Self {
        // The catalog lists some types without their length: the SQL has them whole.
        let columns = columns.iter().map(|info| {
            let (data_type, rest) = definition(kind, &structure.parts.create, &info.name)
                .unwrap_or((info.data_type.clone(), String::new()));
            Column {
                name: info.name.clone(),
                data_type: data_type.clone(),
                nullable: info.nullable,
                primary_key: info.primary_key,
                original: Some(Original {
                    name: info.name.clone(),
                    data_type,
                    nullable: info.nullable,
                    primary_key: info.primary_key,
                    rest,
                }),
                ..Column::default()
            }
        });
        let existing = |items: &[Item]| {
            let existing = |item: &Item| Existing {
                item: item.clone(),
                dropped: false,
            };
            items.iter().map(existing).collect()
        };
        Self {
            kind,
            schema: table.schema.clone(),
            name: table.name.clone(),
            columns: columns.collect(),
            keys: existing(&structure.keys),
            indexes: existing(&structure.indexes),
            new_indexes: Vec::new(),
            table: Some(table),
        }
    }

    pub fn kind(&self) -> DriverKind {
        self.kind
    }

    /// The table that it changes.
    pub fn table(&self) -> Option<&TableRef> {
        self.table.as_ref()
    }

    /// Can this column have another type, or start or stop taking NULL?
    pub fn can_change(&self, column: &Column) -> bool {
        column.original.is_none() || !self.kind.is_sqlite()
    }

    /// Can columns be in or out of the primary key? Changing an existing key is not covered.
    pub fn can_set_primary_key(&self) -> bool {
        self.table.is_none()
            || !self.kind.is_sqlite()
                && self.kind != DriverKind::ClickHouse
                && !self.columns.iter().any(|column| {
                    column
                        .original
                        .as_ref()
                        .is_some_and(|original| original.primary_key)
                })
    }

    /// Forgets the key that the table has, so that it can get another.
    pub(crate) fn drop_primary_key(&mut self) {
        for key in &mut self.keys {
            key.dropped |= key.item.detail.starts_with("PRIMARY");
        }
        for column in &mut self.columns {
            column.primary_key = false;
            if let Some(original) = &mut column.original {
                original.primary_key = false;
            }
        }
    }

    /// Can this column get a foreign key?
    pub fn can_reference(&self, column: &Column) -> bool {
        match self.kind {
            DriverKind::ClickHouse => false,
            DriverKind::DuckDb => self.table.is_none(),
            DriverKind::Sqlite | DriverKind::LibSql => column.original.is_none(),
            _ => true,
        }
    }

    pub fn can_drop_keys(&self) -> bool {
        matches!(
            self.kind,
            DriverKind::Postgres | DriverKind::MySql | DriverKind::SqlServer | DriverKind::Oracle
        )
    }

    /// ClickHouse has another kind of index.
    pub fn can_index(&self) -> bool {
        self.kind != DriverKind::ClickHouse
    }

    /// The names of the columns whose data would be lost.
    pub fn lost(&self) -> Vec<&str> {
        let lost = self.columns.iter().filter(|column| column.dropped);
        lost.filter_map(|column| Some(column.original.as_ref()?.name.as_str()))
            .collect()
    }

    /// The statements to run, in order, or what is missing. None if nothing changes.
    pub fn statements(&self) -> Result<Vec<String>, String> {
        if self.name.trim().is_empty() {
            return Err("Write a name for the table.".into());
        }
        let mut names: Vec<String> = Vec::new();
        for column in self.columns.iter().filter(|column| !column.dropped) {
            let name = column.name.trim().to_lowercase();
            if name.is_empty() {
                return Err("Every column needs a name.".into());
            }
            if names.contains(&name) {
                return Err(format!("There are two columns called {}.", column.name.trim()));
            }
            if column.data_type.trim().is_empty() && !self.kind.is_sqlite() {
                return Err(format!("Choose a type for {}.", column.name.trim()));
            }
            names.push(name);
        }
        if names.is_empty() {
            return Err("A table needs at least one column.".into());
        }
        for index in &self.new_indexes {
            if index.name.trim().is_empty() {
                return Err("Every index needs a name.".into());
            }
            if self.index_columns(index).is_empty() {
                return Err(format!("Choose the columns of the index {}.", index.name.trim()));
            }
        }
        Ok(match &self.table {
            None => self.create_statements(),
            Some(table) if self.kind == DriverKind::MySql => self.mysql_changes(table),
            Some(table) => self.changes(table),
        })
    }

    /// [`Self::statements`] as one script that changes everything or nothing.
    /// ClickHouse and Oracle keep the statements before one that fails.
    pub fn script(&self) -> Result<String, String> {
        let statements = self.statements()?;
        let (begin, end) = match self.kind {
            _ if statements.len() < 2 => ("", ""),
            DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb | DriverKind::Postgres => {
                ("BEGIN;\n", "COMMIT;\n")
            }
            DriverKind::SqlServer => ("SET XACT_ABORT ON;\nBEGIN TRANSACTION;\n", "COMMIT;\n"),
            DriverKind::MySql | DriverKind::ClickHouse | DriverKind::Oracle => ("", ""),
        };
        // DuckDB changes no column while its transaction still knows an index of the table.
        let first = match self.kind {
            DriverKind::DuckDb => self.indexes.iter().filter(|index| index.dropped).count(),
            _ => 0,
        };
        let run =
            |statements: &[String]| -> String { statements.iter().map(|sql| format!("{sql};\n")).collect() };
        let (first, rest) = statements.split_at(first);
        Ok(format!("{}{begin}{}{end}", run(first), run(rest)))
    }

    fn quote(&self, name: &str) -> String {
        self.kind.quote(name.trim())
    }

    /// The table with the name that it will have.
    fn target(&self) -> TableRef {
        TableRef {
            schema: self.schema.clone(),
            name: self.name.trim().into(),
        }
    }

    fn added(&self) -> impl Iterator<Item = &Column> {
        let columns = self.columns.iter().filter(|column| !column.dropped);
        columns.filter(|column| column.original.is_none())
    }

    /// The columns to keep, as they are now and as they should be.
    fn kept(&self) -> impl Iterator<Item = (&Original, &Column)> {
        let columns = self.columns.iter().filter(|column| !column.dropped);
        columns.filter_map(|column| Some((column.original.as_ref()?, column)))
    }

    fn index_columns(&self, index: &Index) -> Vec<String> {
        let columns = index.columns.iter().filter_map(|at| self.columns.get(*at));
        let columns = columns.filter(|column| !column.dropped);
        columns.map(|column| self.quote(&column.name)).collect()
    }

    /// `"name" type DEFAULT x NOT NULL`
    fn column(&self, column: &Column) -> String {
        let mut sql = format!("{} {}", self.quote(&column.name), column.data_type.trim());
        if !column.default.trim().is_empty() {
            sql = format!("{sql} DEFAULT {}", column.default.trim());
        }
        // ClickHouse has it in the type: `Nullable(String)`.
        if (!column.nullable || column.primary_key) && self.kind != DriverKind::ClickHouse {
            sql.push_str(" NOT NULL");
        }
        sql.trim_end().into()
    }

    /// The new primary key, if there is one.
    fn primary_key(&self) -> Option<String> {
        if !self.can_set_primary_key() {
            return None;
        }
        let key = self.columns.iter().filter(|c| c.primary_key && !c.dropped);
        let key: Vec<String> = key.map(|column| self.quote(&column.name)).collect();
        (!key.is_empty()).then(|| format!("PRIMARY KEY {}", structure::list(&key)))
    }

    fn links(&self) -> Vec<String> {
        let columns = self
            .columns
            .iter()
            .filter(|c| !c.dropped && self.can_reference(c));
        columns
            .filter_map(|column| {
                let (table, key) = column.references.as_ref()?;
                Some(structure::foreign_key(
                    &[self.quote(&column.name)],
                    &table.sql_name_for(self.kind),
                    &[self.kind.quote(key)],
                    "NO ACTION",
                    "NO ACTION",
                ))
            })
            .collect()
    }

    fn create_indexes(&self, table: &TableRef) -> Vec<String> {
        if !self.can_index() {
            return Vec::new();
        }
        let target = table.sql_name_for(self.kind);
        let create = |index: &Index| {
            let unique = if index.unique { "UNIQUE " } else { "" };
            // An Oracle index can be in any schema; the others keep it with its table.
            let schema = table.schema.clone().filter(|_| self.kind == DriverKind::Oracle);
            let name = TableRef {
                schema,
                name: index.name.trim().into(),
            };
            format!(
                "CREATE {unique}INDEX {} ON {target} {}",
                name.sql_name_for(self.kind),
                structure::list(&self.index_columns(index))
            )
        };
        self.new_indexes.iter().map(create).collect()
    }

    fn create_statements(&self) -> Vec<String> {
        let mut parts: Vec<String> = self.added().map(|column| self.column(column)).collect();
        let mut end = "";
        let key = self.primary_key();
        if self.kind == DriverKind::ClickHouse {
            end = "\nENGINE = MergeTree";
            // Without a key it needs to be told that there is no order.
            if key.is_none() {
                end = "\nENGINE = MergeTree\nORDER BY tuple()";
            }
        }
        parts.extend(key);
        parts.extend(self.links());
        let table = self.target();
        let head = format!("CREATE TABLE {}", table.sql_name_for(self.kind));
        let mut statements = vec![structure::create_table(&head, &parts) + end];
        statements.extend(self.create_indexes(&table));
        statements
    }

    /// One statement, which MySQL applies whole or not at all.
    fn mysql_changes(&self, table: &TableRef) -> Vec<String> {
        let mut parts = Vec::new();
        for key in self.keys.iter().filter(|key| key.dropped) {
            let name = self.kind.quote(&key.item.name);
            parts.push(match key.item.detail.split(' ').next() {
                Some("PRIMARY") => "DROP PRIMARY KEY".into(),
                Some("FOREIGN") => format!("DROP FOREIGN KEY {name}"),
                Some("UNIQUE") => format!("DROP INDEX {name}"),
                _ => format!("DROP CONSTRAINT {name}"),
            });
        }
        for index in self.indexes.iter().filter(|index| index.dropped) {
            parts.push(format!("DROP INDEX {}", self.kind.quote(&index.item.name)));
        }
        for name in self.lost() {
            parts.push(format!("DROP COLUMN {}", self.kind.quote(name)));
        }
        for (original, column) in self.kept() {
            let old = self.kind.quote(&original.name);
            let name = self.quote(&column.name);
            let required = self.primary_key().is_some() && column.primary_key;
            if original.differs(column) || required && original.nullable {
                let null = if column.nullable && !required {
                    "NULL"
                } else {
                    "NOT NULL"
                };
                let data_type = column.data_type.trim();
                let rest = original.repeated(data_type);
                parts.push(format!("CHANGE COLUMN {old} {name} {data_type} {null}{rest}"));
            } else if old != name {
                parts.push(format!("RENAME COLUMN {old} TO {name}"));
            }
        }
        parts.extend(
            self.added()
                .map(|column| format!("ADD COLUMN {}", self.column(column))),
        );
        parts.extend(self.primary_key().map(|key| format!("ADD {key}")));
        parts.extend(self.links().iter().map(|link| format!("ADD {link}")));
        for index in &self.new_indexes {
            let unique = if index.unique { "UNIQUE " } else { "" };
            let columns = structure::list(&self.index_columns(index));
            parts.push(format!("ADD {unique}INDEX {} {columns}", self.quote(&index.name)));
        }
        let target = self.target();
        if target != *table {
            parts.push(format!("RENAME TO {}", target.sql_name_for(self.kind)));
        }
        if parts.is_empty() {
            return Vec::new();
        }
        let head = format!("ALTER TABLE {}", table.sql_name_for(self.kind));
        vec![format!("{head}\n    {}", parts.join(",\n    "))]
    }

    fn changes(&self, table: &TableRef) -> Vec<String> {
        use DriverKind::*;
        let kind = self.kind;
        let name = table.sql_name_for(kind);
        let alter = format!("ALTER TABLE {name}");
        let mut out = Vec::new();
        for key in self.keys.iter().filter(|key| key.dropped) {
            out.push(format!("{alter} DROP CONSTRAINT {}", kind.quote(&key.item.name)));
        }
        for index in self.indexes.iter().filter(|index| index.dropped) {
            let index = kind.quote(&index.item.name);
            out.push(match (kind, &table.schema) {
                (SqlServer, _) => format!("DROP INDEX {index} ON {name}"),
                (ClickHouse, _) => format!("{alter} DROP INDEX {index}"),
                (_, Some(schema)) => format!("DROP INDEX {}.{index}", kind.quote(schema)),
                _ => format!("DROP INDEX {index}"),
            });
        }
        for column in self.lost() {
            out.push(format!("{alter} DROP COLUMN {}", kind.quote(column)));
        }
        for (original, column) in self.kept() {
            let old = kind.quote(&original.name);
            let new = self.quote(&column.name);
            if old != new {
                out.push(match kind {
                    SqlServer => rename(&format!("{name}.{old}"), column.name.trim(), ", N'COLUMN'"),
                    _ => format!("{alter} RENAME COLUMN {old} TO {new}"),
                });
            }
            let data_type = column.data_type.trim();
            let retyped = original.data_type != data_type;
            let nullable = column.nullable && !(column.primary_key && self.can_set_primary_key());
            let null = if nullable { "NULL" } else { "NOT NULL" };
            let renulled = original.nullable != nullable;
            match kind {
                Sqlite | LibSql => {}
                SqlServer if retyped || renulled => {
                    out.push(format!("{alter} ALTER COLUMN {new} {data_type} {null}"));
                }
                ClickHouse if retyped => out.push(format!("{alter} MODIFY COLUMN {new} {data_type}")),
                Oracle => {
                    let mut change = String::new();
                    if retyped {
                        change = format!(" {data_type}");
                    }
                    // Oracle refuses to set what a column already is.
                    if renulled {
                        change = format!("{change} {null}");
                    }
                    if !change.is_empty() {
                        out.push(format!("{alter} MODIFY ({new}{change})"));
                    }
                }
                Postgres | DuckDb => {
                    if retyped {
                        let using = match kind {
                            Postgres => format!(" USING {new}::{data_type}"),
                            _ => String::new(),
                        };
                        out.push(format!("{alter} ALTER COLUMN {new} TYPE {data_type}{using}"));
                    }
                    if renulled {
                        let action = if nullable { "DROP" } else { "SET" };
                        out.push(format!("{alter} ALTER COLUMN {new} {action} NOT NULL"));
                    }
                }
                _ => {}
            }
        }
        for column in self.added() {
            let definition = self.column(column);
            out.push(match (kind, &column.references) {
                (SqlServer, _) => format!("{alter} ADD {definition}"),
                (Oracle, _) => format!("{alter} ADD ({definition})"),
                (Sqlite | LibSql, Some((table, key))) => format!(
                    "{alter} ADD COLUMN {definition} REFERENCES {} ({})",
                    table.sql_name_for(kind),
                    kind.quote(key)
                ),
                // DuckDB adds no column with a constraint.
                (DuckDb, _) => format!("{alter} ADD COLUMN {}", definition.trim_end_matches(" NOT NULL")),
                _ => format!("{alter} ADD COLUMN {definition}"),
            });
            if kind == DuckDb && definition.ends_with(" NOT NULL") {
                let column = self.quote(&column.name);
                out.push(format!("{alter} ALTER COLUMN {column} SET NOT NULL"));
            }
        }
        out.extend(self.primary_key().map(|key| match kind {
            // It checks a whole script first, when the column still allows NULL.
            SqlServer => format!(
                "EXEC sys.sp_executesql N'{}'",
                format!("{alter} ADD {key}").replace('\'', "''")
            ),
            _ => format!("{alter} ADD {key}"),
        }));
        if !kind.is_sqlite() {
            out.extend(self.links().iter().map(|link| format!("{alter} ADD {link}")));
        }
        let target = self.target();
        if target != *table {
            out.push(match kind {
                SqlServer => rename(&name, &target.name, ""),
                ClickHouse => format!("RENAME TABLE {name} TO {}", target.sql_name_for(kind)),
                _ => format!("{alter} RENAME TO {}", kind.quote(&target.name)),
            });
        }
        // Last, because DuckDB renames no table that has an index.
        out.extend(self.create_indexes(&target));
        out
    }
}

/// SQL Server renames with a procedure.
fn rename(object: &str, name: &str, class: &str) -> String {
    let text = |text: &str| text.replace('\'', "''");
    format!("EXEC sys.sp_rename N'{}', N'{}'{class}", text(object), text(name))
}

impl Original {
    fn differs(&self, column: &Column) -> bool {
        self.data_type != column.data_type.trim() || self.nullable != column.nullable
    }

    /// The other attributes of a MySQL column, for its new type.
    fn repeated(&self, data_type: &str) -> String {
        let data_type = data_type.to_ascii_lowercase();
        let is_text = ["char", "text", "enum", "set"]
            .iter()
            .any(|name| data_type.contains(name));
        let words = words(&self.rest);
        let mut out = String::new();
        let mut at = 0;
        while at < words.len() {
            let is = |offset: usize, word: &str| {
                words
                    .get(at + offset)
                    .is_some_and(|w: &&str| w.eq_ignore_ascii_case(word))
            };
            let skip = if (is(0, "NOT") || is(0, "DEFAULT")) && is(1, "NULL") {
                2
            } else if is(0, "NULL") {
                1
            } else if is(0, "CHARACTER") && !is_text {
                3
            } else if is(0, "COLLATE") && !is_text {
                2
            } else {
                0
            };
            if skip == 0 {
                out = format!("{out} {}", words[at]);
            }
            at += skip.max(1);
        }
        out
    }
}

/// What can be done to a whole table at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// Delete every row and keep the table.
    Empty,
    /// Delete the table or view itself.
    Drop,
}

impl Removal {
    /// Never `CASCADE`: if something else depends on the table, the engine says so.
    pub fn sql(self, kind: DriverKind, target: &TableInfo) -> String {
        let name = target.table.sql_name_for(kind);
        match (self, target.kind, kind) {
            (Self::Drop, TableKind::View, _) => format!("DROP VIEW {name};"),
            (Self::Drop, TableKind::Table, _) => format!("DROP TABLE {name};"),
            // They have no TRUNCATE, or only as another name for this.
            (Self::Empty, _, DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb) => {
                format!("DELETE FROM {name};")
            }
            (Self::Empty, ..) => format!("TRUNCATE TABLE {name};"),
        }
    }
}

/// Runs a script from [`Design::script`] or [`Removal::sql`]. Dropping the future stops it.
pub async fn run(engine: EngineHandle, script: String) -> Result<(), DbError> {
    let (pages, mut results) = mpsc::channel(1);
    let request = Request::Stream { sql: script, pages };
    engine.send(request).map_err(|_| DbError::NotConnected)?;
    while let Some(page) = results.recv().await {
        page?;
    }
    Ok(())
}

/// The type of a column in its `CREATE TABLE`, and what follows it.
pub(crate) fn definition(kind: DriverKind, create: &str, column: &str) -> Option<(String, String)> {
    let body = create.split_once('(')?.1;
    let quoted = kind.quote(column);
    let part = top_level(body).into_iter().find_map(|part| {
        let part = part.trim();
        let mut rest = part.strip_prefix(&quoted);
        if rest.is_none() {
            // SQLite and DuckDB keep names as they were written.
            let (first, after) = part.split_at(words(part).first()?.len());
            let bare = first.trim_matches(['"', '`', '[', ']']);
            rest = bare.eq_ignore_ascii_case(column).then_some(after);
        }
        rest
    })?;
    let words = words(part);
    let ends = |at: usize| {
        const ENDS: [&str; 22] = [
            "NOT",
            "NULL",
            "DEFAULT",
            "COLLATE",
            "GENERATED",
            "PRIMARY",
            "UNIQUE",
            "CHECK",
            "REFERENCES",
            "AUTO_INCREMENT",
            "COMMENT",
            "IDENTITY",
            "CONSTRAINT",
            "AS",
            "ON",
            "CODEC",
            "MATERIALIZED",
            "ALIAS",
            "TTL",
            "EPHEMERAL",
            "INVISIBLE",
            "SPARSE",
        ];
        let word = words[at]
            .split('(')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let set = words
            .get(at + 1)
            .is_some_and(|word| word.eq_ignore_ascii_case("SET"));
        ENDS.contains(&word.as_str()) || word == "CHARACTER" && set
    };
    let end = (0..words.len()).find(|at| ends(*at)).unwrap_or(words.len());
    let (data_type, rest) = words.split_at(end);
    Some((data_type.join(" "), rest.join(" ")))
}

/// Splits at the commas outside brackets and quotes, up to the bracket that closes.
fn top_level(sql: &str) -> Vec<&str> {
    let (mut parts, mut start) = (Vec::new(), 0);
    let end = scan(sql, |at, c, depth| {
        if c == ',' && depth == 0 {
            parts.push(&sql[start..at]);
            start = at + 1;
        }
    });
    parts.push(&sql[start..end]);
    parts
}

/// Splits at the spaces outside brackets and quotes.
pub(crate) fn words(sql: &str) -> Vec<&str> {
    let (mut words, mut start) = (Vec::new(), 0);
    let end = scan(sql, |at, c, depth| {
        if c.is_whitespace() && depth == 0 {
            words.push(&sql[start..at]);
            start = at + c.len_utf8();
        }
    });
    words.push(&sql[start..end]);
    words.retain(|word| !word.is_empty());
    words
}

/// Shows `see` every character outside quotes with the brackets it is in.
/// Returns where a bracket closes that `sql` did not open, or its end.
// shortcut: comments inside a CREATE TABLE are read as SQL, use the lexer in `sql.rs` if types come out wrong.
fn scan(sql: &str, mut see: impl FnMut(usize, char, usize)) -> usize {
    let (mut depth, mut quote) = (0, None);
    for (at, c) in sql.char_indices() {
        match (quote, c) {
            (Some(end), c) if c == end => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '[') => quote = Some(']'),
            (None, '(') => depth += 1,
            (None, ')') if depth == 0 => return at,
            (None, ')') => depth -= 1,
            (None, c) => see(at, c, depth),
        }
    }
    sql.len()
}

/// Common types of an engine. The first one numbers the rows by itself, where
/// the engine has that. Any other can be written.
pub fn types(kind: DriverKind) -> &'static [&'static str] {
    match kind {
        DriverKind::Sqlite | DriverKind::LibSql => &["INTEGER", "TEXT", "REAL", "NUMERIC", "BLOB"],
        DriverKind::DuckDb => &[
            "BIGINT",
            "INTEGER",
            "VARCHAR",
            "BOOLEAN",
            "DOUBLE",
            "DECIMAL(18,2)",
            "DATE",
            "TIMESTAMP",
            "TIMESTAMPTZ",
            "UUID",
            "JSON",
            "BLOB",
        ],
        DriverKind::Postgres => &[
            "bigint GENERATED BY DEFAULT AS IDENTITY",
            "integer",
            "bigint",
            "text",
            "varchar(100)",
            "boolean",
            "numeric(12,2)",
            "double precision",
            "date",
            "timestamp",
            "timestamptz",
            "uuid",
            "jsonb",
            "bytea",
        ],
        DriverKind::MySql => &[
            "BIGINT AUTO_INCREMENT",
            "INT",
            "BIGINT",
            "VARCHAR(100)",
            "TEXT",
            "BOOLEAN",
            "DECIMAL(12,2)",
            "DOUBLE",
            "DATE",
            "DATETIME",
            "TIMESTAMP",
            "JSON",
            "BLOB",
        ],
        DriverKind::SqlServer => &[
            "BIGINT IDENTITY(1,1)",
            "INT",
            "BIGINT",
            "NVARCHAR(100)",
            "NVARCHAR(MAX)",
            "BIT",
            "DECIMAL(12,2)",
            "FLOAT",
            "DATE",
            "DATETIME2",
            "DATETIMEOFFSET",
            "UNIQUEIDENTIFIER",
            "VARBINARY(MAX)",
        ],
        DriverKind::ClickHouse => &[
            "UInt64",
            "Int64",
            "Int32",
            "String",
            "Nullable(String)",
            "LowCardinality(String)",
            "Bool",
            "Float64",
            "Nullable(Float64)",
            "Decimal(18, 2)",
            "Date32",
            "DateTime",
            "DateTime64(3)",
            "UUID",
        ],
        DriverKind::Oracle => &[
            "NUMBER GENERATED BY DEFAULT AS IDENTITY",
            "NUMBER",
            "NUMBER(12,2)",
            "VARCHAR2(100 CHAR)",
            "CLOB",
            "BINARY_DOUBLE",
            "DATE",
            "TIMESTAMP",
            "TIMESTAMP WITH TIME ZONE",
            "RAW(16)",
            "BLOB",
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_come_whole_from_the_create_table() {
        let mysql = "CREATE TABLE `a (b` (\n  `id` bigint unsigned NOT NULL AUTO_INCREMENT,\n  \
                     `na,me` varchar(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT 'a, (b' COMMENT 'x',\n  \
                     `kind` enum('a','b c') NOT NULL,\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB";
        // The bracket in the table name is not the one that opens the columns.
        assert_eq!(definition(DriverKind::MySql, mysql, "missing"), None);
        let mysql = mysql.replacen("a (b", "ab", 1);
        let of = |column| definition(DriverKind::MySql, &mysql, column).unwrap_or_default();
        assert_eq!(of("id").0, "bigint unsigned");
        assert_eq!(of("kind").0, "enum('a','b c')");
        let (data_type, rest) = of("na,me");
        assert_eq!(data_type, "varchar(20)");
        let original = Original {
            rest,
            ..Original::default()
        };
        assert_eq!(original.repeated("INT"), " DEFAULT 'a, (b' COMMENT 'x'");
        assert!(original
            .repeated("text")
            .starts_with(" CHARACTER SET utf8mb4 COLLATE"));
        let sqlite =
            "create table t(Id integer primary key, [b c] varchar (10) not null, plain, d double precision)";
        let of = |column| {
            definition(DriverKind::Sqlite, sqlite, column)
                .unwrap_or_default()
                .0
        };
        assert_eq!(of("id"), "integer");
        assert_eq!(of("b c"), "varchar (10)");
        assert_eq!(of("plain"), "");
        assert_eq!(of("d"), "double precision");
    }

    #[test]
    fn says_what_is_missing() {
        let mut design = Design::create(DriverKind::Postgres, None);
        assert!(design.statements().is_err());
        design.name = "t".into();
        assert_eq!(design.statements().unwrap().len(), 1);
        design.columns.push(Column {
            name: "ID ".into(),
            data_type: "text".into(),
            ..Column::default()
        });
        assert!(design.statements().unwrap_err().contains("two columns called ID"));
        design.columns[1].dropped = true;
        design.new_indexes.push(Index {
            name: "i".into(),
            unique: false,
            columns: vec![1],
        });
        assert!(design
            .statements()
            .unwrap_err()
            .contains("columns of the index i"));
    }
}
