//! DuckDB is synchronous. Keep an anchor alive for the workspace (including
//! in-memory databases), and give each blocking operation its own connection.
mod cursor;

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use duckdb::{params, params_from_iter, types::Value as Bound, AccessMode, Config, Connection};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::import::{self, ImportBatch, Next};
use crate::structure::{self, Item, Structure};
use crate::transaction::Session;
use crate::{
    ColumnInfo, DatabaseDriver, DbError, DriverKind, QueryCursor, QueryOptions, TableInfo, TableKind,
    TableRef, Value,
};

/// How many rows an import writes with each statement.
const INSERT_ROWS: usize = 100;

type Anchor = Arc<Mutex<Option<Connection>>>;

pub struct DuckDbDriver {
    anchor: Anchor,
    label: String,
    read_only: bool,
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, DbError> + Send + 'static,
) -> Result<T, DbError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| DbError::Internal(e.to_string()))?
}

fn session(anchor: &Anchor) -> Result<Connection, DbError> {
    Ok(anchor
        .lock()
        .map_err(|_| DbError::NotConnected)?
        .as_ref()
        .ok_or(DbError::NotConnected)?
        .try_clone()?)
}

impl DuckDbDriver {
    pub async fn open_with_access(path: &Path, read_only: bool) -> Result<Self, DbError> {
        let path = path.to_owned();
        blocking(move || {
            let memory = path == Path::new(":memory:");
            if memory && read_only {
                return Err(DbError::InvalidConfig(
                    "Read-only DuckDB needs an existing database file.".into(),
                ));
            }
            let mut config = Config::default().enable_autoload_extension(false)?;
            if read_only {
                config = config
                    .access_mode(AccessMode::ReadOnly)?
                    .enable_external_access(false)?;
            }
            let (db, label) = if memory {
                (
                    Connection::open_in_memory_with_flags(config)?,
                    "DuckDB :memory:".into(),
                )
            } else {
                if !path.is_file() {
                    return Err(DbError::FileNotFound(path));
                }
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                (Connection::open_with_flags(path.canonicalize()?, config)?, name)
            };
            Ok(Self {
                anchor: Arc::new(Mutex::new(Some(db))),
                label,
                read_only,
            })
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    ) -> Result<T, DbError> {
        let anchor = self.anchor.clone();
        blocking(move || work(&mut session(&anchor)?)).await
    }
}

// Use the catalog's column lists for composite keys, never parse constraint SQL.
const COLUMNS: &str = "
    SELECT c.table_schema, c.table_name, c.column_name, c.data_type, c.is_nullable = 'YES',
           EXISTS (SELECT 1 FROM duckdb_constraints() k
                   WHERE k.database_name=c.table_catalog AND k.schema_name=c.table_schema
                   AND k.table_name=c.table_name AND k.constraint_type='PRIMARY KEY'
                   AND list_contains(k.constraint_column_names,c.column_name))
    FROM information_schema.columns c
    JOIN information_schema.tables t USING(table_catalog,table_schema,table_name)
    WHERE c.table_catalog=current_database()
    AND ( ($1 IS NULL AND t.table_type='BASE TABLE') OR (c.table_schema=$1 AND c.table_name=$2) )
    ORDER BY c.table_schema, c.table_name, c.ordinal_position";

fn columns(db: &Connection, table: Option<&TableRef>) -> Result<Vec<(TableRef, ColumnInfo)>, DbError> {
    let mut statement = db.prepare(COLUMNS)?;
    let args = params![
        table.map(|t| t.schema.as_deref().unwrap_or("main")),
        table.map(|t| t.name.as_str())
    ];
    let rows = statement.query_map(args, |r| {
        Ok((
            TableRef {
                schema: Some(r.get(0)?),
                name: r.get(1)?,
            },
            ColumnInfo {
                name: r.get(2)?,
                data_type: r.get(3)?,
                nullable: r.get(4)?,
                primary_key: r.get(5)?,
            },
        ))
    })?;
    Ok(rows.collect::<duckdb::Result<_>>()?)
}

#[async_trait]
impl DatabaseDriver for DuckDbDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::DuckDb
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn is_read_only(&self) -> bool {
        self.read_only
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        self.run(|db| {
            let mut stmt = db.prepare(
                "SELECT table_schema,table_name,table_type FROM information_schema.tables
                WHERE table_catalog=current_database() AND table_type IN ('BASE TABLE','VIEW')
                ORDER BY table_schema,table_name",
            )?;
            let tables = stmt.query_map([], |r| {
                Ok(TableInfo {
                    table: TableRef {
                        schema: Some(r.get(0)?),
                        name: r.get(1)?,
                    },
                    kind: if r.get::<_, String>(2)? == "VIEW" {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
                })
            })?;
            Ok(tables.collect::<duckdb::Result<_>>()?)
        })
        .await
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let table = table.clone();
        self.run(move |db| Ok(columns(db, Some(&table))?.into_iter().map(|(_, c)| c).collect()))
            .await
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        self.run(|db| {
            let tx = db.transaction()?;
            let mut builder = crate::schema::Builder::new(DriverKind::DuckDb);
            for (table, column) in columns(&tx, None)? {
                builder.column(table, column);
            }
            let mut stmt = tx.prepare(
                "SELECT schema_name,table_name,unnest(constraint_column_names),
                referenced_table,unnest(referenced_column_names),constraint_index FROM duckdb_constraints()
                WHERE database_name=current_database() AND constraint_type='FOREIGN KEY'",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let schema = Some(row.get::<_, String>(0)?);
                builder.link(
                    row.get::<_, i64>(5)?.to_string(),
                    TableRef {
                        schema: schema.clone(),
                        name: row.get(1)?,
                    },
                    row.get(2)?,
                    TableRef {
                        schema,
                        name: row.get(3)?,
                    },
                    row.get(4)?,
                );
            }
            Ok(builder.finish())
        })
        .await
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let table = table.clone();
        self.run(move |db| {
            let tx = db.transaction()?;
            let schema = table.schema.as_deref().unwrap_or("main");
            let args = [schema, table.name.as_str()];
            let items = |sql: &str| -> Result<Vec<(String, String, String)>, DbError> {
                let mut stmt = tx.prepare(sql)?;
                let rows = stmt.query_map(args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                Ok(rows.collect::<duckdb::Result<_>>()?)
            };
            let mut out = Structure::default();
            for (_, _, sql) in items(
                "SELECT '', '', sql FROM duckdb_tables()
                 WHERE database_name=current_database() AND schema_name=$1 AND table_name=$2
                 UNION ALL SELECT '', '', sql FROM duckdb_views()
                 WHERE database_name=current_database() AND schema_name=$1 AND view_name=$2",
            )? {
                out.push_table(&sql);
            }
            // DuckDB writes the types into the table, but not the sequences of its defaults.
            for (schema, name, sql) in items(
                "SELECT schema_name, sequence_name, sql FROM duckdb_sequences() s
                 WHERE database_name=current_database() AND EXISTS (
                   SELECT 1 FROM duckdb_columns() c WHERE c.database_name=current_database()
                   AND c.schema_name=$1 AND c.table_name=$2 AND contains(c.column_default, 'nextval(')
                   AND contains(c.column_default, s.sequence_name))
                 ORDER BY schema_name, sequence_name",
            )? {
                let sequence = TableRef {
                    schema: Some(schema),
                    name,
                };
                // Its options, which start where the next number does.
                if let Some(at) = sql.find(" INCREMENT BY ") {
                    let name = sequence.sql_name();
                    out.parts
                        .before
                        .push(format!("CREATE SEQUENCE {name}{}", &sql[at..]));
                }
            }
            for (name, _, _) in items(
                "SELECT column_name, '', '' FROM information_schema.columns
                 WHERE table_catalog=current_database() AND table_schema=$1 AND table_name=$2
                 AND is_generated='ALWAYS'",
            )? {
                out.parts.computed.push(name);
            }
            if out.sql.is_empty() {
                return Err(structure::missing(&table));
            }
            for (name, detail, _) in items(
                "SELECT COALESCE(constraint_name, ''), constraint_text, '' FROM duckdb_constraints()
                 WHERE database_name=current_database() AND schema_name=$1 AND table_name=$2
                 AND constraint_type IN ('PRIMARY KEY','UNIQUE','FOREIGN KEY')
                 ORDER BY list_position(['PRIMARY KEY','UNIQUE','FOREIGN KEY'], constraint_type),
                 constraint_index",
            )? {
                out.keys.push(Item { name, detail });
            }
            for (name, detail, sql) in items(
                "SELECT index_name, CASE WHEN is_unique THEN 'UNIQUE ' ELSE '' END
                 || '(' || replace(replace(trim(expressions, '[]'), '''\"', ''), '\"''', '') || ')', sql FROM duckdb_indexes()
                 WHERE database_name=current_database() AND schema_name=$1 AND table_name=$2
                 ORDER BY index_name",
            )? {
                out.push_index(&sql);
                out.indexes.push(Item { name, detail });
            }
            Ok(out)
        })
        .await
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        self.run(move |db| {
            let raw: String = db.query_row(&command, [], |r| r.get(1))?;
            crate::plan::duckdb(&raw)
        })
        .await
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        cursor::execute(self.anchor.clone(), self.read_only, sql, options)
    }

    async fn begin(&self) -> Result<Box<dyn Session>, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let anchor = self.anchor.clone();
        blocking(move || Ok(Box::new(cursor::Open::begin(session(&anchor)?)?) as Box<dyn Session>)).await
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let statements = plan.statements().to_vec();
        self.run(move |db| {
            let tx = db.transaction()?;
            for sql in statements {
                crate::edits::check_count(tx.execute(&sql, [])? as u64)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    async fn import(
        &self,
        setup: Option<String>,
        table: &TableRef,
        columns: &[String],
        mut rows: mpsc::Receiver<ImportBatch>,
        cancel: &CancellationToken,
    ) -> Result<u64, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let (table, columns) = (table.clone(), columns.to_vec());
        let cancel = cancel.clone();
        self.run(move |db| {
            let tx = db.transaction()?;
            if let Some(sql) = setup {
                tx.execute(&sql, [])?;
            }
            let schema = table.schema.as_deref().unwrap_or_default();
            // DuckDB checks these keys against the rows already written, not
            // against those that are written with them.
            let own_parent: bool = tx.query_row(
                "SELECT count(*) > 0 FROM duckdb_constraints() WHERE constraint_type = 'FOREIGN KEY'
                 AND table_name = ? AND referenced_table = table_name AND schema_name = coalesce(nullif(?, ''), schema_name)",
                [&table.name, schema],
                |row| row.get(0),
            )?;
            let names: Vec<_> = columns.iter().map(|name| DriverKind::DuckDb.quote(name)).collect();
            let insert = format!("INSERT INTO {} ({}) VALUES ", table.sql_name(), names.join(", "));
            let row = format!("({})", vec!["?"; columns.len()].join(", "));
            let size = if own_parent { 1 } else { INSERT_ROWS };
            let mut written = 0;
            while let Next::Rows(batch) =
                tokio::runtime::Handle::current().block_on(import::recv_batch(&mut rows, &cancel))?
            {
                for rows in batch.chunks(size) {
                    if cancel.is_cancelled() {
                        return Err(DbError::Cancelled);
                    }
                    let values = rows.iter().flatten().map(|v| match v {
                        Value::Bool(v) => Bound::Boolean(*v),
                        Value::Text(v) => Bound::Text(v.clone()),
                        Value::Bytes(v) => Bound::Blob(v.clone()),
                        Value::Null => Bound::Null,
                        Value::Int(v) => Bound::BigInt(*v),
                        Value::Float(v) => Bound::Double(*v),
                    });
                    let sql = format!("{insert}{}", vec![row.as_str(); rows.len()].join(", "));
                    tx.prepare_cached(&sql)?.execute(params_from_iter(values))?;
                    written += rows.len() as u64;
                }
            }
            tx.commit()?;
            Ok(written)
        })
        .await
    }

    async fn close(&self) {
        let anchor = self.anchor.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut db) = anchor.lock() {
                db.take();
            }
        })
        .await;
    }
}
