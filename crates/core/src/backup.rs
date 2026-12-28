//! Tables and views with their rows, as one SQL script that creates them again.
//!
//! The script leaves out what CastorDB does not read: functions, users and
//! permissions, for example. Tables come first and their rows after, then
//! indexes, foreign keys and triggers, and views at the end, so that nothing
//! refers to something that does not exist yet.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::driver::DatabaseDriver;
use crate::export::partial_path;
use crate::insert::{InsertInto, Writer};
use crate::structure::Parts;
use crate::{ColumnMeta, DbError, DriverKind, QueryOptions, TableInfo, TableKind, TableRef};

/// Rows read at a time.
const PAGE_ROWS: usize = 1_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// What is being read now.
    pub table: String,
    /// Tables whose rows are written.
    pub tables: usize,
    pub rows: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running(Progress),
    /// The file is complete.
    Finished {
        path: PathBuf,
        rows: u64,
    },
    /// Stopped by the user. Like a failed one, it leaves no file.
    Cancelled,
    Failed(String),
}

/// Writes `tables` to `path` and returns the number of rows. The file is
/// written next to `path` and renamed at the end, so a backup that fails or is
/// cancelled leaves `path` untouched.
///
/// shortcut: each table is read by itself, so changes made meanwhile can leave
/// two tables out of step; read them in one snapshot when a driver offers it.
pub async fn write(
    driver: &dyn DatabaseDriver,
    path: PathBuf,
    tables: Vec<TableInfo>,
    cancel: CancellationToken,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<u64, DbError> {
    let part = partial_path(&path);
    let result = async {
        let mut script = Script {
            driver,
            kind: driver.kind(),
            file: tokio::fs::File::create(&part).await?,
            progress: Progress::default(),
            report: &progress,
        };
        tokio::select! {
            biased;
            // Dropping the script stops its query.
            _ = cancel.cancelled() => return Err(DbError::Cancelled),
            result = script.write(tables) => result?,
        }
        script.file.sync_all().await?;
        let rows = script.progress.rows;
        drop(script);
        tokio::fs::rename(&part, &path).await?;
        Ok(rows)
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    result
}

struct Script<'a, F> {
    driver: &'a dyn DatabaseDriver,
    kind: DriverKind,
    file: tokio::fs::File,
    progress: Progress,
    report: &'a F,
}

impl<F: Fn(Progress) + Send + Sync> Script<'_, F> {
    async fn write(&mut self, objects: Vec<TableInfo>) -> Result<(), DbError> {
        let (mut tables, mut views) = (Vec::new(), Vec::new());
        for object in objects {
            self.reading(&object.table);
            let parts = self
                .driver
                .structure(&object.table)
                .await
                .map_err(|error| about(&object.table, error))?
                .parts;
            // Something else creates it, and fills it too.
            if parts.create.is_empty() {
                continue;
            }
            match object.kind {
                TableKind::Table => tables.push((object.table, parts)),
                TableKind::View => views.push((object.table, parts)),
            }
        }
        let tables = self.parents_first(tables).await?;
        let views = views_in_order(views);

        self.text(&format!(
            "-- {} backup, made with CastorDB.\n-- Run it in an empty database.\n",
            self.kind
        ))
        .await?;
        self.text(start(self.kind)).await?;
        let every = |part: fn(&Parts) -> &Vec<String>| -> Vec<String> {
            tables
                .iter()
                .flat_map(|(_, parts)| part(parts))
                .cloned()
                .collect()
        };
        let mut before = schemas(self.kind, tables.iter().chain(&views));
        before.extend(every(|parts| &parts.before));
        let mut seen = HashSet::new();
        before.retain(|statement| seen.insert(statement.clone()));
        self.section("Schemas, types and sequences", &before).await?;
        for (table, parts) in &tables {
            self.section(&table.display_name(), std::slice::from_ref(&parts.create))
                .await?;
        }
        for (table, parts) in &tables {
            self.rows(table, &parts.computed)
                .await
                .map_err(|error| about(table, error))?;
            self.progress.tables += 1;
        }
        self.section("Indexes and counters", &every(|parts| &parts.after))
            .await?;
        self.section("Foreign keys", &every(|parts| &parts.links)).await?;
        self.section("Triggers", &every(|parts| &parts.triggers)).await?;
        for (view, parts) in &views {
            let statements = [&[parts.create.clone()][..], &parts.after, &parts.triggers].concat();
            self.section(&view.display_name(), &statements).await?;
        }
        self.text(end(self.kind)).await
    }

    fn reading(&mut self, table: &TableRef) {
        self.progress.table = table.display_name();
        (self.report)(self.progress.clone());
    }

    async fn text(&mut self, text: &str) -> Result<(), DbError> {
        Ok(self.file.write_all(text.as_bytes()).await?)
    }

    async fn section(&mut self, title: &str, statements: &[String]) -> Result<(), DbError> {
        if !statements.is_empty() {
            let statements = statements.join("\n");
            self.text(&format!("\n-- {}\n{statements}\n", one_line(title)))
                .await?;
        }
        Ok(())
    }

    async fn rows(&mut self, table: &TableRef, computed: &[String]) -> Result<(), DbError> {
        self.reading(table);
        let columns: Vec<ColumnMeta> = self
            .driver
            .list_columns(table)
            .await?
            .into_iter()
            .filter(|column| !computed.contains(&column.name))
            .map(|column| ColumnMeta {
                name: column.name,
                type_name: column.data_type,
            })
            .collect();
        if columns.is_empty() {
            return Ok(());
        }
        let names: Vec<_> = columns
            .iter()
            .map(|column| self.kind.quote(&column.name))
            .collect();
        // Each partition and child table has a turn of its own.
        let only = if self.kind == DriverKind::Postgres {
            "ONLY "
        } else {
            ""
        };
        let sql = format!(
            "SELECT {} FROM {only}{}",
            names.join(", "),
            table.sql_name_for(self.kind)
        );
        let into = InsertInto {
            kind: self.kind,
            table: table.clone(),
        };
        let mut writer = Writer::new(&into, &columns, Vec::new());
        let mut cursor = self.driver.execute(sql, QueryOptions::new(PAGE_ROWS));
        let before = self.progress.rows;
        while let Some(page) = cursor.next_page().await? {
            if page.rows.is_empty() {
                continue;
            }
            if self.progress.rows == before {
                let title = one_line(&table.display_name());
                self.text(&format!("\n-- Rows of {title}\n")).await?;
            }
            writer.rows(&page.rows)?;
            self.file.write_all(&writer.take()).await?;
            self.progress.rows += page.rows.len() as u64;
            (self.report)(self.progress.clone());
        }
        Ok(self.file.write_all(&writer.finish()?).await?)
    }

    /// Tables after the ones that their foreign keys refer to.
    async fn parents_first(&self, tables: Vec<(TableRef, Parts)>) -> Result<Vec<(TableRef, Parts)>, DbError> {
        // The other engines add the keys at the end or check them there.
        if self.kind != DriverKind::DuckDb {
            return Ok(tables);
        }
        let schema = self.driver.schema().await?;
        let places: HashMap<_, _> = tables
            .iter()
            .enumerate()
            .map(|(place, (table, _))| (table, place))
            .collect();
        let place = |entity: usize| places.get(&schema.tables[entity].table).copied();
        let mut needs = vec![Vec::new(); tables.len()];
        for link in &schema.links {
            if let (Some(child), Some(parent)) = (place(link.from.table), place(link.to.table)) {
                needs[child].push(parent);
            }
        }
        Ok(in_order(tables, &needs))
    }
}

/// Keeps a name with line breaks inside its comment.
fn one_line(name: &str) -> String {
    name.replace(['\n', '\r'], " ")
}

fn about(table: &TableRef, error: DbError) -> DbError {
    if error.is_cancelled() {
        return error;
    }
    DbError::Export(format!("{}: {error}", table.display_name()))
}

fn start(kind: DriverKind) -> &'static str {
    match kind {
        // One transaction also makes this much faster than one per statement.
        DriverKind::Sqlite | DriverKind::LibSql => "\nBEGIN;\nPRAGMA defer_foreign_keys = ON;\n",
        DriverKind::MySql => {
            "\nSET NAMES utf8mb4;\nSET SESSION time_zone = '+00:00';\n\
             SET @castordb_sql_mode = @@sql_mode;\nSET SESSION sql_mode = 'NO_AUTO_VALUE_ON_ZERO';\n"
        }
        DriverKind::SqlServer => "\nSET ANSI_NULLS, QUOTED_IDENTIFIER ON;\n",
        DriverKind::Oracle => "-- In SQL*Plus or SQLcl, run this first: SET DEFINE OFF SQLBLANKLINES ON\n",
        DriverKind::Postgres | DriverKind::DuckDb | DriverKind::ClickHouse => "",
    }
}

fn end(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Sqlite | DriverKind::LibSql => "\nCOMMIT;\n",
        DriverKind::MySql => "\nSET SESSION sql_mode = @castordb_sql_mode;\n",
        _ => "",
    }
}

/// Statements that create the schemas of `objects`, except the ones every database has.
pub(crate) fn schemas<'a>(
    kind: DriverKind,
    objects: impl Iterator<Item = &'a (TableRef, Parts)>,
) -> Vec<String> {
    let statements = objects.filter_map(move |(table, _)| {
        let schema = table.schema.as_deref()?;
        let name = kind.quote(schema);
        match (kind, schema) {
            (DriverKind::Postgres, "public")
            | (DriverKind::DuckDb, "main")
            | (DriverKind::SqlServer, "dbo") => None,
            (DriverKind::Postgres | DriverKind::DuckDb, _) => {
                Some(format!("CREATE SCHEMA IF NOT EXISTS {name};"))
            }
            (DriverKind::SqlServer, _) => {
                let text = |text: &str| text.replace('\'', "''");
                Some(format!(
                    "IF SCHEMA_ID(N'{}') IS NULL EXEC(N'CREATE SCHEMA {}');",
                    text(schema),
                    text(&name)
                ))
            }
            _ => None,
        }
    });
    statements.collect()
}

/// Views after the ones that they read from, judging by the names in their SQL.
fn views_in_order(views: Vec<(TableRef, Parts)>) -> Vec<(TableRef, Parts)> {
    let sql: Vec<_> = views
        .iter()
        .map(|(_, parts)| parts.create.to_lowercase())
        .collect();
    let names: Vec<_> = views.iter().map(|(view, _)| view.name.to_lowercase()).collect();
    let needs: Vec<Vec<usize>> = sql
        .iter()
        .map(|sql| (0..names.len()).filter(|&i| mentions(sql, &names[i])).collect())
        .collect();
    in_order(views, &needs)
}

fn mentions(sql: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    sql.match_indices(name)
        .any(|(at, _)| !sql[..at].ends_with(word) && !sql[at + name.len()..].starts_with(word))
}

/// `items`, each one after those it `needs`. A circle is cut somewhere.
pub(crate) fn in_order<T>(items: Vec<T>, needs: &[Vec<usize>]) -> Vec<T> {
    let mut order = Vec::with_capacity(items.len());
    let mut seen = vec![false; items.len()];
    for first in 0..items.len() {
        // The items being visited, with how many of their needs are done.
        let mut path = vec![(first, 0)];
        while let Some((item, done)) = path.pop() {
            if done == 0 && std::mem::replace(&mut seen[item], true) {
                continue;
            }
            match needs[item].get(done) {
                Some(&next) => path.extend([(item, done + 1), (next, 0)]),
                None => order.push(item),
            }
        }
    }
    let mut items: Vec<_> = items.into_iter().map(Some).collect();
    order.into_iter().filter_map(|item| items[item].take()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_comes_after_what_it_needs() {
        // 0 needs 2, which needs 1; 3 and 4 need each other, and 4 itself.
        let needs = [vec![2], vec![], vec![1], vec![4], vec![4, 3]];
        assert_eq!(
            in_order(vec!['a', 'b', 'c', 'd', 'e'], &needs),
            ['b', 'c', 'a', 'e', 'd']
        );

        let view = |name: &str, create: &str| {
            let table = TableRef {
                schema: None,
                name: name.into(),
            };
            let parts = Parts {
                create: create.into(),
                ..Parts::default()
            };
            (table, parts)
        };
        let views = vec![
            view("all_totals", "CREATE VIEW all_totals AS SELECT * FROM \"Totals\""),
            view(
                "Totals",
                "CREATE VIEW Totals AS SELECT all_totals_ago FROM orders",
            ),
        ];
        let names: Vec<_> = views_in_order(views)
            .into_iter()
            .map(|(view, _)| view.name)
            .collect();
        assert_eq!(names, ["Totals", "all_totals"]);
    }
}
