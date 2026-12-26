//! Copies tables, with their columns and rows, to another database that can
//! have another engine.
//!
//! [`plan`] decides what to create and how each value converts, and the engine
//! of the target runs it. Every table is one transaction: a table that fails
//! leaves nothing behind and does not stop the others.

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::backup::in_order;
use crate::convert::{declared, fitting, Type};
use crate::driver::DatabaseDriver;
use crate::engine::{EngineHandle, Request};
use crate::import::ImportBatch;
use crate::schema::{Entity, Link, Schema};
use crate::{structure, ColumnInfo, DbError, DriverKind, QueryOptions, Row, TableRef};

/// What to copy and how, from [`plan`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    steps: Vec<Step>,
    /// Foreign keys to add after the rows.
    links: Vec<Late>,
    /// What stays behind.
    pub notes: Vec<String>,
}

impl Plan {
    /// The statements that create the tables, and the foreign keys to add later.
    pub(crate) fn statements(&self) -> (Vec<String>, Vec<String>) {
        (
            self.steps.iter().filter_map(|step| step.create.clone()).collect(),
            self.links.iter().map(|link| link.sql.clone()).collect(),
        )
    }

    pub fn tables(&self) -> usize {
        self.steps.len()
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    /// `SELECT` for the source.
    read: String,
    from: TableRef,
    to: TableRef,
    /// None when the table is already there and only gets the rows.
    create: Option<String>,
    columns: Vec<String>,
    /// How the values change, or None to leave them as they are.
    types: Vec<Option<(Type, DriverKind)>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Late {
    /// The steps that must have worked.
    needs: Vec<usize>,
    /// `orders → customers`
    name: String,
    sql: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// What is being copied now.
    pub table: String,
    /// Tables already copied or failed.
    pub tables: usize,
    pub rows: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Tables that are complete, and their rows.
    pub tables: usize,
    pub rows: u64,
    /// One message for each table that was not copied.
    pub failed: Vec<String>,
    /// What could not be done with the tables that were.
    pub notes: Vec<String>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running(Progress),
    Done(Arc<Outcome>),
}

/// The schemas that tables can go to, the usual one first. None is the only
/// choice where a connection sees just one.
pub fn schemas(kind: DriverKind, schema: &Schema) -> Vec<Option<String>> {
    let usual = match kind {
        DriverKind::Postgres => Some("public"),
        DriverKind::SqlServer => Some("dbo"),
        DriverKind::DuckDb => Some("main"),
        _ => None,
    };
    let mut all: Vec<_> = schema.tables.iter().map(|t| t.table.schema.clone()).collect();
    all.sort();
    all.dedup();
    all.retain(|name| name.as_deref() != usual);
    all.insert(0, usual.map(String::from));
    all
}

/// The table of the target that gets the rows of `table`, if there is one.
pub fn existing<'a>(table: &TableRef, target: &'a Schema, into: Option<&str>) -> Option<&'a Entity> {
    let found = target.tables.iter().filter(|entity| {
        entity.table.schema.as_deref() == into && entity.table.name.eq_ignore_ascii_case(&table.name)
    });
    found.max_by_key(|entity| entity.table.name == table.name)
}

/// Copies the `chosen` tables of `source` to the schema `into` of `target`.
/// Tables that exist there only get the rows. Fails when that cannot work.
pub fn plan(
    (source, from): (&Schema, DriverKind),
    (target, to): (&Schema, DriverKind),
    into: Option<&str>,
    chosen: &[usize],
) -> Result<Plan, String> {
    let mut plan = Plan::default();
    let place = |table: usize| chosen.iter().position(|&at| at == table);
    let mut needs = vec![Vec::new(); chosen.len()];
    for link in &source.links {
        if let (Some(child), Some(parent)) = (place(link.from.table), place(link.to.table)) {
            needs[child].push(parent);
        }
    }
    let chosen = in_order(chosen.to_vec(), &needs);
    let place = |table: usize| chosen.iter().position(|&at| at == table);

    // The keys that columns are part of have types with a limit.
    let linked: HashSet<_> = source
        .links
        .iter()
        .flat_map(|link| [link.from, link.to])
        .map(|end| (end.table, end.column))
        .collect();
    let found = |table: usize| existing(&source.tables[table].table, target, into);
    let name = |table: usize| match found(table) {
        Some(entity) => entity.table.clone(),
        None => TableRef {
            schema: into.map(String::from),
            name: folded(&source.tables[table].table.name, from, to),
        },
    };

    let mut inline = vec![Vec::new(); chosen.len()];
    for key in &source.keys {
        let Some((child, parent)) = key.first().map(|link| (link.from.table, link.to.table)) else {
            continue;
        };
        let Some(step) = place(child).filter(|_| found(child).is_none()) else {
            continue;
        };
        let title = format!(
            "{} → {}",
            name(child).display_name(),
            source.tables[parent].table.display_name()
        );
        let mut skip = |why: &str| {
            plan.notes
                .push(format!("{title}: no foreign key, because {why}."))
        };
        if to == DriverKind::ClickHouse {
            skip("ClickHouse has none");
            continue;
        }
        let columns = |end: fn(&Link) -> crate::schema::Endpoint| -> Vec<String> {
            key.iter()
                .map(end)
                .map(|end| source.tables[end.table].columns[end.column].name.clone())
                .collect()
        };
        let (own, mut theirs) = (columns(|link| link.from), columns(|link| link.to));
        // Only a primary key is copied, and a foreign key needs something unique.
        let unique = match (found(parent), place(parent)) {
            (Some(entity), _) => {
                let renamed = theirs.iter().map(|name| column(&entity.columns, name));
                match renamed.collect::<Option<Vec<_>>>() {
                    Some(columns) => {
                        theirs = columns.iter().map(|column| column.name.clone()).collect();
                        is_primary_key(&entity.columns, &theirs)
                    }
                    None => false,
                }
            }
            (None, Some(_)) => {
                let unique = is_primary_key(&source.tables[parent].columns, &theirs);
                theirs = theirs.iter().map(|name| folded(name, from, to)).collect();
                unique
            }
            (None, None) => {
                skip("that table is not copied");
                continue;
            }
        };
        if !unique {
            skip("it does not point to the primary key");
            continue;
        }
        let quoted = |names: &[String]| -> Vec<String> { names.iter().map(|name| to.quote(name)).collect() };
        let own: Vec<_> = own.iter().map(|name| folded(name, from, to)).collect();
        let link = structure::foreign_key(
            &quoted(&own),
            &name(parent).sql_name_for(to),
            &quoted(&theirs),
            "NO ACTION",
            "NO ACTION",
        );
        let before = place(parent);
        if !to.is_sqlite() && to != DriverKind::DuckDb {
            plan.links.push(Late {
                needs: [Some(step), before].into_iter().flatten().collect(),
                name: title,
                sql: format!("ALTER TABLE {} ADD {link}", name(child).sql_name_for(to)),
            });
        } else if before.is_some_and(|before| before > step) {
            skip("the two tables need each other");
        } else if child == parent && to == DriverKind::DuckDb {
            skip("DuckDB cannot check it while it adds the rows");
        } else if child == parent {
            // A row can come before the one it points to.
            inline[step].push(format!("{link} DEFERRABLE INITIALLY DEFERRED"));
        } else {
            inline[step].push(link);
        }
    }

    let mut names = HashSet::new();
    for (step, &table) in chosen.iter().enumerate() {
        let entity = &source.tables[table];
        let to_table = name(table);
        if !names.insert(to_table.name.to_lowercase()) {
            return Err(format!("Two of the tables would be called {}.", to_table.name));
        }
        if entity.columns.is_empty() {
            return Err(format!("{} has no columns.", entity.table.display_name()));
        }
        let mut into = Vec::new();
        let mut types = Vec::new();
        let mut create = None;
        if let Some(there) = found(table) {
            for info in &entity.columns {
                let Some(other) = column(&there.columns, &info.name) else {
                    return Err(format!(
                        "{} is already there without the column {}.",
                        to_table.display_name(),
                        info.name
                    ));
                };
                types.push(fitting((from, &info.data_type), (to, &other.data_type)).map(|fit| (fit, to)));
                into.push(other.name.clone());
            }
        } else {
            let mut parts = Vec::new();
            let is_key = |info: &ColumnInfo| {
                // In ClickHouse it only sorts: rows can repeat it.
                info.primary_key && (from != DriverKind::ClickHouse || to == from)
            };
            for (at, info) in entity.columns.iter().enumerate() {
                let same = from == to || from.is_sqlite() && to.is_sqlite();
                let required = !info.nullable || is_key(info);
                let (data_type, convert) = if same && declared(from, &info.data_type) {
                    (info.data_type.clone(), None)
                } else {
                    let kind = Type::of(from, &info.data_type);
                    let name = kind.sql(to, is_key(info) || linked.contains(&(table, at)));
                    match to {
                        DriverKind::ClickHouse if !required => (format!("Nullable({name})"), Some(kind)),
                        _ => (name.into_owned(), Some(kind)),
                    }
                };
                let name = folded(&info.name, from, to);
                let null = if required && to != DriverKind::ClickHouse {
                    " NOT NULL"
                } else {
                    ""
                };
                parts.push(format!("{} {data_type}{null}", to.quote(&name)));
                into.push(name);
                types.push(convert.map(|kind| (kind, to)));
            }
            let key: Vec<_> = entity
                .columns
                .iter()
                .zip(&into)
                .filter(|(info, _)| is_key(info))
                .collect();
            let key: Vec<_> = key.iter().map(|(_, name)| to.quote(name)).collect();
            if !key.is_empty() {
                parts.push(format!("PRIMARY KEY {}", structure::list(&key)));
            }
            parts.append(&mut inline[step]);
            let head = format!("CREATE TABLE {}", to_table.sql_name_for(to));
            let end = match to {
                DriverKind::ClickHouse if key.is_empty() => "\nENGINE = MergeTree\nORDER BY tuple()",
                DriverKind::ClickHouse => "\nENGINE = MergeTree",
                _ => "",
            };
            create = Some(structure::create_table(&head, &parts) + end);
        }
        let columns: Vec<_> = entity.columns.iter().map(|info| from.quote(&info.name)).collect();
        plan.steps.push(Step {
            read: format!(
                "SELECT {} FROM {}",
                columns.join(", "),
                entity.table.sql_name_for(from)
            ),
            from: entity.table.clone(),
            to: to_table,
            create,
            columns: into,
            types,
        });
    }
    if to == DriverKind::Oracle && from != to && !plan.steps.is_empty() {
        plan.notes.push("Oracle keeps empty text as NULL.".into());
    }
    Ok(plan)
}

/// Oracle writes plain names in capitals, and the others mostly do not.
pub(crate) fn folded(name: &str, from: DriverKind, to: DriverKind) -> String {
    let oracle = DriverKind::Oracle;
    if to == oracle && from != oracle && !name.contains(char::is_uppercase) {
        name.to_uppercase()
    } else if from == oracle && to != oracle && !name.contains(char::is_lowercase) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

fn column<'a>(columns: &'a [ColumnInfo], name: &str) -> Option<&'a ColumnInfo> {
    let exact = columns.iter().find(|column| column.name == name);
    exact.or_else(|| {
        columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(name))
    })
}

fn is_primary_key(columns: &[ColumnInfo], names: &[String]) -> bool {
    let key: HashSet<_> = columns
        .iter()
        .filter(|c| c.primary_key)
        .map(|c| &c.name)
        .collect();
    key == names.iter().collect()
}

/// Runs `plan` in `driver`, reading the rows from `source`.
pub async fn run(
    driver: &dyn DatabaseDriver,
    source: &EngineHandle,
    plan: &Plan,
    cancel: &CancellationToken,
    progress: impl Fn(Progress) + Send + Sync,
) -> Outcome {
    let mut out = Outcome::default();
    let mut failed = HashSet::new();
    for (at, step) in plan.steps.iter().enumerate() {
        let report = |rows| {
            progress(Progress {
                table: step.from.display_name(),
                tables: at,
                rows: out.rows + rows,
            });
        };
        report(0);
        let (batches, rows) = mpsc::channel(2);
        let read = async {
            let last = match step.read(source, &batches, report).await {
                Ok(()) => ImportBatch::Done,
                Err(error) => ImportBatch::Failed(error),
            };
            // The driver is gone if it failed first, and that error is the one to tell.
            let _ = batches.send(last).await;
        };
        let write = driver.import(step.create.clone(), &step.to, &step.columns, rows, cancel);
        match tokio::join!(read, write).1 {
            Ok(rows) => {
                out.tables += 1;
                out.rows += rows;
            }
            Err(DbError::Cancelled) => {
                out.cancelled = true;
                break;
            }
            Err(error) => {
                // Also when it was stopped, if the driver tells what stays behind.
                failed.insert(at);
                out.failed.push(format!("{}: {error}", step.from.display_name()));
                if cancel.is_cancelled() {
                    out.cancelled = true;
                    break;
                }
            }
        }
    }
    for link in &plan.links {
        let result = if out.cancelled || cancel.is_cancelled() {
            Err("The copy was stopped.".into())
        } else if link.needs.iter().any(|step| failed.contains(step)) {
            Err("One of the tables was not copied.".into())
        } else {
            execute(driver, &link.sql)
                .await
                .map_err(|error| error.to_string())
        };
        if let Err(error) = result {
            out.notes.push(format!("{}: no foreign key. {error}", link.name));
        }
    }
    out
}

async fn execute(driver: &dyn DatabaseDriver, sql: &str) -> Result<(), DbError> {
    let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(1));
    while cursor.next_page().await?.is_some() {}
    Ok(())
}

impl Step {
    async fn read(
        &self,
        source: &EngineHandle,
        batches: &mpsc::Sender<ImportBatch>,
        report: impl Fn(u64),
    ) -> Result<(), DbError> {
        let (pages, mut rows) = mpsc::channel(2);
        let request = Request::Stream {
            sql: self.read.clone(),
            pages,
        };
        source.send(request).map_err(|_| DbError::NotConnected)?;
        let mut count = 0;
        loop {
            let page = tokio::select! {
                // The driver failed or was cancelled.
                _ = batches.closed() => return Ok(()),
                page = rows.recv() => page,
            };
            let Some(page) = page.transpose()? else {
                return Ok(());
            };
            count += page.len() as u64;
            let page = page.into_iter().map(|row| self.convert(row));
            let page = page.collect::<Result<Vec<_>, _>>()?;
            if batches.send(ImportBatch::Rows(page)).await.is_err() {
                return Ok(());
            }
            report(count);
        }
    }

    fn convert(&self, row: Row) -> Result<Row, DbError> {
        let mut values = Vec::with_capacity(row.len());
        for ((value, convert), name) in row.into_iter().zip(&self.types).zip(&self.columns) {
            values.push(match convert {
                None => value,
                Some((kind, to)) => kind.value(*to, value).map_err(|why| {
                    let hint = match self.create {
                        Some(_) => ". Create the table in the target first, with a type that fits, to add its rows there",
                        None => "",
                    };
                    DbError::Import(format!("column {name}: {why}{hint}."))
                })?,
            });
        }
        Ok(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Builder;
    use DriverKind::*;

    /// `child` points to `parent`, which points to itself and to `child`.
    fn shop(kind: DriverKind, types: [&str; 2]) -> Schema {
        let table = |name: &str| TableRef {
            schema: (kind == Postgres).then(|| "public".into()),
            name: name.into(),
        };
        let mut builder = Builder::new(kind);
        for (name, columns) in [
            ("child", ["id", "parent_id", "code"]),
            ("parent", ["id", "child_id", "boss"]),
        ] {
            for (at, column) in columns.into_iter().enumerate() {
                let info = ColumnInfo {
                    name: column.into(),
                    data_type: types[usize::from(column == "code")].into(),
                    nullable: at > 0,
                    primary_key: at == 0,
                };
                builder.column(table(name), info);
            }
        }
        for (from, column, to) in [
            ("child", "parent_id", "parent"),
            ("parent", "child_id", "child"),
            ("parent", "boss", "parent"),
        ] {
            builder.link(column.into(), table(from), column.into(), table(to), "id".into());
        }
        builder.finish()
    }

    fn sql(plan: &Plan) -> Vec<&str> {
        let created = plan.steps.iter().filter_map(|step| step.create.as_deref());
        created
            .chain(plan.links.iter().map(|link| link.sql.as_str()))
            .collect()
    }

    #[test]
    fn foreign_keys_wait_for_the_rows_or_go_with_the_table() {
        let source = shop(MySql, ["int unsigned", "text"]);
        let empty = Schema::default();
        let late = plan((&source, MySql), (&empty, Postgres), Some("app"), &[0, 1]).unwrap();
        assert_eq!(late.notes, [""; 0]);
        assert_eq!(
            sql(&late),
            [
                "CREATE TABLE \"app\".\"parent\" (\n    \"id\" BIGINT NOT NULL,\n    \"child_id\" BIGINT,\n    \
                 \"boss\" BIGINT,\n    PRIMARY KEY (\"id\")\n)",
                "CREATE TABLE \"app\".\"child\" (\n    \"id\" BIGINT NOT NULL,\n    \"parent_id\" BIGINT,\n    \
                 \"code\" TEXT,\n    PRIMARY KEY (\"id\")\n)",
                "ALTER TABLE \"app\".\"child\" ADD FOREIGN KEY (\"parent_id\") REFERENCES \"app\".\"parent\" (\"id\")",
                "ALTER TABLE \"app\".\"parent\" ADD FOREIGN KEY (\"child_id\") REFERENCES \"app\".\"child\" (\"id\")",
                "ALTER TABLE \"app\".\"parent\" ADD FOREIGN KEY (\"boss\") REFERENCES \"app\".\"parent\" (\"id\")",
            ]
        );
        // SQLite cannot add them later, so one side of the circle stays behind.
        let inline = plan((&source, MySql), (&empty, Sqlite), None, &[0, 1]).unwrap();
        assert_eq!(inline.notes.len(), 1, "{:?}", inline.notes);
        assert!(inline.notes[0].starts_with("parent → child: no foreign key"));
        assert!(inline.links.is_empty());
        let created = sql(&inline);
        assert!(
            created[0].contains("(\"boss\") REFERENCES \"parent\" (\"id\") DEFERRABLE INITIALLY DEFERRED")
        );
        assert!(created[1].contains("(\"parent_id\") REFERENCES \"parent\" (\"id\")\n"));
        // A foreign key needs its other table.
        let alone = plan((&source, MySql), (&empty, Postgres), None, &[0]).unwrap();
        assert!(alone.links.is_empty() && alone.notes[0].contains("is not copied"));
    }

    #[test]
    fn oracle_names_change_case_and_its_text_keys_have_a_limit() {
        let source = shop(Postgres, ["text", "mood"]);
        let empty = Schema::default();
        let to_oracle = plan((&source, Postgres), (&empty, Oracle), None, &[0, 1]).unwrap();
        let child = sql(&to_oracle)[1];
        assert!(child.contains("CREATE TABLE \"CHILD\""), "{child}");
        assert!(
            child.contains("\"PARENT_ID\" VARCHAR2(4000)") && child.contains("\"CODE\" CLOB"),
            "{child}"
        );
        // The same engine keeps its types, except those that somebody made.
        let twin = plan((&source, Postgres), (&empty, Postgres), None, &[0]).unwrap();
        assert!(sql(&twin)[0].contains("\"parent_id\" text,\n    \"code\" TEXT"));
        let clickhouse = plan((&source, Postgres), (&empty, ClickHouse), None, &[0]).unwrap();
        assert!(
            sql(&clickhouse)[0].contains("`id` String,\n    `parent_id` Nullable(String)")
                || sql(&clickhouse)[0].contains("\"id\" String,\n    \"parent_id\" Nullable(String)")
        );
        assert!(sql(&clickhouse)[0].ends_with("ENGINE = MergeTree"));
    }

    #[test]
    fn a_table_that_is_there_only_gets_the_rows() {
        let source = shop(MySql, ["int", "text"]);
        let mut target = shop(Postgres, ["bigint", "text"]);
        target.tables[0].table.name = "Child".into();
        target.tables[0].columns[1].name = "Parent_ID".into();
        let into = Some("public");
        let both = plan((&source, MySql), (&target, Postgres), into, &[0, 1]).unwrap();
        assert!(sql(&both).is_empty());
        let child = &both.steps[1];
        assert_eq!(
            (child.to.name.as_str(), child.columns[1].as_str()),
            ("Child", "Parent_ID")
        );
        assert_eq!(child.types[0], Some((Type::Int(64), Postgres)));
        // Its parent is there too, in a schema that also has it.
        assert!(existing(&source.tables[0].table, &target, Some("other")).is_none());
        target.tables[0].columns.pop();
        let error = plan((&source, MySql), (&target, Postgres), into, &[0]).unwrap_err();
        assert_eq!(error, "public.Child is already there without the column code.");
        assert_eq!(schemas(Postgres, &target), [Some("public".into())]);
        assert_eq!(schemas(Oracle, &Schema::default()), [None]);
    }
}
