//! The space each table takes, and the indexes that no query reads.

use tokio::sync::mpsc;

use crate::browse::literal;
use crate::engine::{EngineHandle, Request};
use crate::types::Row;
use crate::{DbError, DriverKind, TableRef};

/// Bytes on disk. `None` is a number the engine does not give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Size {
    pub table: TableRef,
    /// An estimate, except in SQL Server and ClickHouse.
    pub rows: Option<u64>,
    pub data: Option<u64>,
    pub indexes: Option<u64>,
}

impl Size {
    pub fn total(&self) -> Option<u64> {
        match (self.data, self.indexes) {
            (None, None) => None,
            (data, indexes) => Some(data.unwrap_or(0) + indexes.unwrap_or(0)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub table: TableRef,
    pub name: String,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unused {
    /// When the server began to count, as in `2026-12-28 09:30`.
    pub since: String,
    /// Without the ones behind a key, which are needed even if no query reads them.
    pub indexes: Vec<Index>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sizes {
    /// The largest first.
    pub tables: Vec<Size>,
    /// `None` if the engine does not count the use of its indexes. The error
    /// is often a missing permission, which does not affect the sizes.
    pub unused: Option<Result<Unused, String>>,
}

/// Reads both lists. Dropping the future stops the queries.
pub async fn read(engine: EngineHandle, kind: DriverKind) -> Result<Sizes, DbError> {
    let mut tables = match kind {
        DriverKind::DuckDb => duckdb(&engine).await?,
        _ => rows(&engine, tables_sql(kind).into())
            .await?
            .iter()
            .map(size)
            .collect(),
    };
    tables.sort_by(|a, b| {
        let name = |size: &Size| size.table.display_name();
        b.total().cmp(&a.total()).then_with(|| name(a).cmp(&name(b)))
    });
    let unused = match unused_sql(kind) {
        Some((since, indexes)) => Some(
            unused(&engine, since, indexes)
                .await
                .map_err(|error| error.to_string()),
        ),
        None => None,
    };
    Ok(Sizes { tables, unused })
}

/// Gives schema, name, rows, bytes of data and bytes of indexes.
fn tables_sql(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Sqlite | DriverKind::LibSql => {
            "SELECT NULL, m.tbl_name, NULL,
                    SUM(CASE m.type WHEN 'table' THEN s.bytes ELSE 0 END),
                    SUM(CASE m.type WHEN 'index' THEN s.bytes ELSE 0 END)
             FROM sqlite_master m
             JOIN (SELECT name, SUM(pgsize) AS bytes FROM dbstat GROUP BY name) s ON s.name = m.name
             WHERE m.tbl_name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
             GROUP BY m.tbl_name"
        }
        // A partitioned table is empty: its partitions are listed instead.
        DriverKind::Postgres => {
            "SELECT n.nspname::text, c.relname::text,
                    CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint END,
                    pg_table_size(c.oid), pg_indexes_size(c.oid)
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'm') AND n.nspname NOT IN ('pg_catalog', 'information_schema')
               AND n.nspname !~ '^pg_(toast|temp)'"
        }
        DriverKind::MySql => {
            "SELECT NULL, CAST(TABLE_NAME AS CHAR), TABLE_ROWS, DATA_LENGTH, INDEX_LENGTH
             FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE'"
        }
        DriverKind::SqlServer => {
            "SELECT s.name, t.name,
                    (SELECT SUM(r.rows) FROM sys.partitions r
                     WHERE r.object_id = t.object_id AND r.index_id IN (0, 1)),
                    COALESCE(SUM(CASE WHEN p.index_id IN (0, 1) THEN a.total_pages END), 0) * 8192,
                    COALESCE(SUM(CASE WHEN p.index_id > 1 THEN a.total_pages END), 0) * 8192
             FROM sys.tables t
             JOIN sys.schemas s ON s.schema_id = t.schema_id
             JOIN sys.partitions p ON p.object_id = t.object_id
             LEFT JOIN sys.allocation_units a ON a.container_id = p.partition_id
             WHERE t.is_ms_shipped = 0
             GROUP BY s.name, t.name, t.object_id"
        }
        // Only the user's own: seeing the segments of others needs a role.
        DriverKind::Oracle => {
            "SELECT USER, t.table_name, MAX(t.num_rows), COALESCE(SUM(s.data), 0), COALESCE(SUM(s.idx), 0)
             FROM user_tables t LEFT JOIN (
                 SELECT segment_name AS table_name, bytes AS data, 0 AS idx FROM user_segments
                 WHERE segment_type IN ('TABLE', 'TABLE PARTITION', 'TABLE SUBPARTITION')
                 UNION ALL
                 SELECT l.table_name, g.bytes, 0 FROM user_segments g
                 JOIN user_lobs l ON l.segment_name = g.segment_name
                 UNION ALL
                 SELECT i.table_name, 0, g.bytes FROM user_segments g
                 JOIN user_indexes i ON i.index_name = g.segment_name
             ) s ON s.table_name = t.table_name
             WHERE t.dropped = 'NO'
             GROUP BY t.table_name"
        }
        // Its indexes live inside the parts of the table.
        DriverKind::ClickHouse => {
            "SELECT NULL, name, total_rows, total_bytes, NULL FROM system.tables
             WHERE database = currentDatabase() AND NOT startsWith(name, '.inner') AND total_bytes IS NOT NULL"
        }
        DriverKind::DuckDb => {
            "SELECT schema_name, table_name, estimated_size, NULL, NULL FROM duckdb_tables()
             WHERE NOT internal AND database_name = current_database()"
        }
    }
}

/// Two queries. One gives the moment from which the server counts, or nothing
/// if it does not, and the other the schema, table, name and bytes of each
/// index that no query has read.
fn unused_sql(kind: DriverKind) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        DriverKind::Postgres => (
            "SELECT COALESCE(to_char(stats_reset, 'YYYY-MM-DD HH24:MI'), 'the database was created')
             FROM pg_catalog.pg_stat_database
             WHERE datname = current_database() AND current_setting('track_counts') = 'on'",
            "SELECT s.schemaname::text, s.relname::text, s.indexrelname::text, pg_relation_size(s.indexrelid)
             FROM pg_catalog.pg_stat_user_indexes s
             JOIN pg_catalog.pg_index i ON i.indexrelid = s.indexrelid
             WHERE s.idx_scan = 0 AND NOT i.indisunique AND NOT i.indisexclusion",
        ),
        // MariaDB leaves the performance schema off unless told otherwise.
        // The size of one index needs access to the `mysql` database.
        DriverKind::MySql => (
            "SELECT DATE_FORMAT(NOW() - INTERVAL s.VARIABLE_VALUE SECOND, '%Y-%m-%d %H:%i')
             FROM performance_schema.global_status s
             JOIN performance_schema.setup_instruments i ON i.NAME = 'wait/io/table/sql/handler'
             WHERE s.VARIABLE_NAME = 'Uptime' AND i.ENABLED = 'YES'",
            "SELECT NULL, CAST(u.OBJECT_NAME AS CHAR), CAST(u.INDEX_NAME AS CHAR), NULL
             FROM performance_schema.table_io_waits_summary_by_index_usage u
             JOIN information_schema.STATISTICS s
               ON s.TABLE_SCHEMA = u.OBJECT_SCHEMA AND s.TABLE_NAME = u.OBJECT_NAME
              AND s.INDEX_NAME = u.INDEX_NAME AND s.SEQ_IN_INDEX = 1
             WHERE u.OBJECT_SCHEMA = DATABASE() AND u.COUNT_STAR = 0 AND s.NON_UNIQUE = 1
               AND NOT EXISTS (SELECT 1 FROM information_schema.KEY_COLUMN_USAGE k
                               WHERE k.TABLE_SCHEMA = s.TABLE_SCHEMA AND k.TABLE_NAME = s.TABLE_NAME
                                 AND k.COLUMN_NAME = s.COLUMN_NAME AND k.ORDINAL_POSITION = 1
                                 AND k.REFERENCED_TABLE_NAME IS NOT NULL)",
        ),
        DriverKind::SqlServer => (
            "SELECT CONVERT(varchar(16), sqlserver_start_time, 120) FROM sys.dm_os_sys_info",
            "SELECT s.name, t.name, i.name,
                    (SELECT SUM(a.total_pages) * 8192 FROM sys.partitions p
                     JOIN sys.allocation_units a ON a.container_id = p.partition_id
                     WHERE p.object_id = i.object_id AND p.index_id = i.index_id)
             FROM sys.indexes i
             JOIN sys.tables t ON t.object_id = i.object_id
             JOIN sys.schemas s ON s.schema_id = t.schema_id
             LEFT JOIN sys.dm_db_index_usage_stats u
               ON u.database_id = DB_ID() AND u.object_id = i.object_id AND u.index_id = i.index_id
             WHERE t.is_ms_shipped = 0 AND i.type IN (2, 6) AND i.is_unique = 0 AND i.is_disabled = 0
               AND COALESCE(u.user_seeks + u.user_scans + u.user_lookups, 0) = 0",
        ),
        // An index on a foreign key avoids locks, which are not counted as use.
        DriverKind::Oracle => (
            "SELECT 'the server began to count' FROM dual",
            "SELECT USER, i.table_name, i.index_name,
                    (SELECT SUM(s.bytes) FROM user_segments s WHERE s.segment_name = i.index_name)
             FROM user_indexes i
             WHERE i.uniqueness = 'NONUNIQUE' AND i.index_type <> 'LOB' AND i.dropped = 'NO'
               AND NOT EXISTS (SELECT 1 FROM dba_index_usage u
                               WHERE u.owner = USER AND u.name = i.index_name)
               AND NOT EXISTS (SELECT 1 FROM user_constraints c WHERE c.index_name = i.index_name)
               AND NOT EXISTS (SELECT 1 FROM user_constraints c
                               JOIN user_cons_columns k ON k.constraint_name = c.constraint_name
                               JOIN user_ind_columns n ON n.column_name = k.column_name
                               WHERE c.constraint_type = 'R' AND c.table_name = i.table_name
                                 AND k.position = 1 AND n.column_position = 1
                                 AND n.index_name = i.index_name)",
        ),
        DriverKind::Sqlite | DriverKind::LibSql | DriverKind::ClickHouse | DriverKind::DuckDb => return None,
    })
}

async fn unused(engine: &EngineHandle, since: &str, indexes: &str) -> Result<Unused, DbError> {
    let since = match rows(engine, since.into()).await?.first() {
        Some(row) => text(row, 0),
        None => {
            return Err(DbError::Edit(
                "This server does not count the use of its indexes.",
            ))
        }
    };
    let mut indexes: Vec<_> = rows(engine, indexes.into())
        .await?
        .iter()
        .map(|row| Index {
            table: table(row),
            name: text(row, 2),
            bytes: number(row, 3),
        })
        .collect();
    indexes.sort_by(|a, b| {
        let name = |index: &Index| (index.table.display_name(), index.name.clone());
        b.bytes.cmp(&a.bytes).then_with(|| name(a).cmp(&name(b)))
    });
    Ok(Unused { since, indexes })
}

/// DuckDB says which blocks each column uses, one table at a time.
async fn duckdb(engine: &EngineHandle) -> Result<Vec<Size>, DbError> {
    /// Tables per query, to keep it short.
    const TABLES: usize = 100;
    let kind = DriverKind::DuckDb;
    let mut tables: Vec<_> = rows(engine, tables_sql(kind).into())
        .await?
        .iter()
        .map(size)
        .collect();
    for some in tables.chunks_mut(TABLES) {
        let mut parts = Vec::with_capacity(some.len());
        for (position, size) in some.iter().enumerate() {
            let name = literal(kind, &size.table.sql_name_for(kind))
                .map_err(|error| DbError::InvalidConfig(error.into()))?;
            // Blocks not written yet have the number -1, or none.
            parts.push(format!(
                "SELECT {position}, (SELECT count(DISTINCT block) FROM (
                     SELECT unnest(list_append(additional_block_ids, block_id)) AS block
                     FROM pragma_storage_info({name})) WHERE block >= 0)
                     * (SELECT block_size FROM pragma_database_size()
                        WHERE database_name = current_database())"
            ));
        }
        for row in rows(engine, parts.join("\nUNION ALL ")).await? {
            let position = number(&row, 0).and_then(|position| usize::try_from(position).ok());
            if let Some(size) = position.and_then(|position| some.get_mut(position)) {
                size.data = number(&row, 1).filter(|&bytes| bytes > 0);
            }
        }
    }
    Ok(tables)
}

async fn rows(engine: &EngineHandle, sql: String) -> Result<Vec<Row>, DbError> {
    let (pages, mut answer) = mpsc::channel(1);
    engine
        .send(Request::Stream { sql, pages })
        .map_err(|_| DbError::NotConnected)?;
    let mut rows = Vec::new();
    while let Some(page) = answer.recv().await {
        rows.extend(page?);
    }
    Ok(rows)
}

fn size(row: &Row) -> Size {
    Size {
        table: table(row),
        rows: number(row, 2),
        data: number(row, 3),
        indexes: number(row, 4),
    }
}

fn table(row: &Row) -> TableRef {
    TableRef {
        schema: Some(text(row, 0)).filter(|schema| !schema.is_empty()),
        name: text(row, 1),
    }
}

fn text(row: &Row, index: usize) -> String {
    row.get(index)
        .map(|value| value.to_text().into_owned())
        .unwrap_or_default()
}

fn number(row: &Row, index: usize) -> Option<u64> {
    text(row, index).parse().ok()
}
