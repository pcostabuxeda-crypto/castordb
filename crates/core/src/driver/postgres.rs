//! PostgreSQL driver.
//!
//! MVP scope: connection, introspection of `information_schema`, raw-SQL
//! execution streamed in pages, and server-side cancellation through
//! `pg_cancel_backend`. Planned next: server-side cursors
//! (`DECLARE ... CURSOR` + `FETCH n`) so that the server, not the TCP buffer,
//! holds back the rows of huge results.

use std::net::Ipv4Addr;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::postgres::{
    PgConnectOptions, PgConnection, PgPool, PgPoolOptions, PgQueryResult, PgRow, PgSslMode,
};
use sqlx::{AssertSqlSafe, Connection as _, Postgres, Row as _, TypeInfo, ValueRef};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{tls, DatabaseDriver};
use crate::activity::{Running, MAX_SQL};
use crate::config::{DriverKind, PostgresConfig, SslMode};
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::query::{self, PageSender, QueryCursor, QueryOptions, RowCodec};
use crate::structure::{self, Item, Structure};
use crate::transaction::{self, Session, State, SAVEPOINT};
use crate::types::{quote_identifier, ColumnInfo, Row, TableInfo, TableKind, TableRef, Value};

/// One per open query tab plus headroom for introspection.
const MAX_CONNECTIONS: u32 = 8;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const APPLICATION_NAME: &str = "castordb";

const CODEC: RowCodec<Postgres> = RowCodec {
    kind: DriverKind::Postgres,
    decode_row,
    rows_affected,
    describe: true,
};

/// Driver for PostgreSQL servers.
pub struct PostgresDriver {
    pool: PgPool,
    label: String,
    read_only: bool,
}

impl PostgresDriver {
    pub async fn connect(config: &PostgresConfig) -> Result<Self, DbError> {
        Self::connect_with_access(config, false, None).await
    }

    pub(super) async fn connect_with_access(
        config: &PostgresConfig,
        read_only: bool,
        tunnel: Option<u16>,
    ) -> Result<Self, DbError> {
        // `new()` also honours PGPASSWORD / .pgpass when no password is given.
        let mut options = PgConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.user)
            .database(&config.database)
            .ssl_mode(match config.ssl_mode {
                SslMode::Disable => PgSslMode::Disable,
                SslMode::Prefer => PgSslMode::Prefer,
                SslMode::Require => PgSslMode::Require,
                SslMode::VerifyFull => PgSslMode::VerifyFull,
            })
            .application_name(APPLICATION_NAME);
        if let Some(port) = tunnel {
            options = options.hostaddr(Ipv4Addr::LOCALHOST).port(port);
        }
        if let Some(pem) = tls::ca_bundle(config.ssl_mode, config.ca_file.as_deref()).await? {
            options = options.ssl_root_cert_from_pem(pem);
        }
        if read_only {
            options = options.options([("default_transaction_read_only", "on")]);
        }
        if let Some(password) = &config.password {
            options = options.password(password);
        }

        // Open one connection up front: a pool would hide "connection refused"
        // or "password authentication failed" behind a generic timeout.
        let probe = tokio::time::timeout(CONNECT_TIMEOUT, PgConnection::connect_with(&options))
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??;
        // Closing is best effort: the connection was only a check.
        let _ = probe.close().await;

        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .connect_lazy_with(options);
        Ok(Self {
            pool,
            label: config.label(),
            read_only,
        })
    }
}

/// What a backup needs to know about the columns of table `oid`. `free` are
/// their definitions, which it changes so that the table accepts every value.
async fn backup_columns(
    tx: &mut PgConnection,
    oid: sqlx::postgres::types::Oid,
    target: &str,
    free: &mut [String],
    parts: &mut structure::Parts,
) -> Result<(), DbError> {
    let types = sqlx::query_scalar::<_, String>(
        "
        SELECT 'CREATE TYPE ' || quote_ident(n.nspname) || '.' || quote_ident(t.typname) || ' AS ENUM ('
               || (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder)
                   FROM pg_catalog.pg_enum e WHERE e.enumtypid = t.oid) || ');'
        FROM pg_catalog.pg_type t JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
        WHERE t.typtype = 'e' AND EXISTS (
            SELECT 1 FROM pg_catalog.pg_attribute a
            WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped AND a.atttypid IN (t.oid, t.typarray))
        ORDER BY 1",
    )
    .bind(oid)
    .fetch_all(&mut *tx)
    .await?;
    parts.before.extend(types);
    let columns = sqlx::query(
        "
        SELECT a.attname::text, a.attgenerated <> '', a.attidentity = 'a', s.name,
               CASE WHEN s.name IS NOT NULL AND has_sequence_privilege(s.name, 'USAGE, SELECT')
                    THEN pg_catalog.pg_sequence_last_value(s.name::regclass)::text END
        FROM pg_catalog.pg_attribute a
        CROSS JOIN LATERAL (SELECT pg_catalog.pg_get_serial_sequence($2, a.attname)) AS s(name)
        WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
    )
    .bind(oid)
    .bind(target)
    .fetch_all(&mut *tx)
    .await?;
    for (row, definition) in columns.iter().zip(free) {
        let name: String = row.try_get(0)?;
        let quoted = quote_identifier(&name);
        if row.try_get(2)? {
            *definition = definition.replacen(
                "GENERATED ALWAYS AS IDENTITY",
                "GENERATED BY DEFAULT AS IDENTITY",
                1,
            );
            parts.after.push(format!(
                "ALTER TABLE {target} ALTER COLUMN {quoted} SET GENERATED ALWAYS;"
            ));
        }
        if row.try_get::<Option<String>, _>(3)?.is_some() {
            // The rows keep their numbers, so the next one must follow the last.
            let last = row
                .try_get::<Option<String>, _>(4)?
                .unwrap_or_else(|| "NULL".into());
            let text = |text: &str| format!("'{}'", text.replace('\'', "''"));
            parts.after.push(format!(
                "SELECT setval(pg_get_serial_sequence({}, {}), GREATEST(max({quoted}), {last})) FROM {target};",
                text(target),
                text(&name),
            ));
        }
        if row.try_get(1)? {
            parts.computed.push(name);
        }
    }
    Ok(())
}

#[async_trait]
impl DatabaseDriver for PostgresDriver {
    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL statement_timeout = '15s'")
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query(AssertSqlSafe(command))
            .persistent(false)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        let raw = row.try_get_raw(0)?;
        let bytes = raw
            .as_bytes()
            .map_err(|_| DbError::Internal("Missing PostgreSQL query plan.".into()))?;
        crate::plan::postgres(bytes)
    }

    fn kind(&self) -> DriverKind {
        DriverKind::Postgres
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn running_queries(&self) -> Result<Vec<Running>, DbError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT pid::text, coalesce(usename::text, ''), coalesce(datname::text, ''), \
               concat_ws(' · ', nullif(application_name, ''), host(client_addr)), \
               extract(epoch FROM clock_timestamp() - query_start)::float8, \
               CASE WHEN wait_event_type = 'Lock' \
                 THEN 'Blocked by ' || array_to_string(pg_blocking_pids(pid), ', ') \
                 ELSE coalesce(wait_event_type || ' ' || wait_event, '') END, \
               left(query, {MAX_SQL}) \
             FROM pg_stat_activity \
             WHERE state = 'active' AND backend_type = 'client backend' AND pid <> pg_backend_pid() \
             ORDER BY query_start"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(Running {
                    id: row.try_get(0)?,
                    user: row.try_get(1)?,
                    database: row.try_get(2)?,
                    client: row.try_get(3)?,
                    seconds: row.try_get(4)?,
                    state: row.try_get(5)?,
                    sql: row.try_get(6)?,
                })
            })
            .collect()
    }

    async fn stop_query(&self, id: &str) -> Result<(), DbError> {
        let found: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1::int)")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        if found {
            Ok(())
        } else {
            Err(DbError::Finished)
        }
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT table_schema::text, table_name::text, table_type::text \
             FROM information_schema.tables \
             WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
               AND table_schema NOT LIKE 'pg_toast%' \
             ORDER BY table_schema, table_name",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let schema: String = row.try_get(0)?;
                let name: String = row.try_get(1)?;
                let table_type: String = row.try_get(2)?;
                Ok(TableInfo {
                    table: TableRef {
                        schema: Some(schema),
                        name,
                    },
                    kind: if table_type == "VIEW" {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
                })
            })
            .collect()
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let schema = table.schema.as_deref().unwrap_or("public");
        let rows = sqlx::query(
            "SELECT c.column_name::text, c.data_type::text, (c.is_nullable = 'YES') AS nullable, \
                    EXISTS ( \
                        SELECT 1 FROM information_schema.table_constraints tc \
                        JOIN information_schema.key_column_usage k \
                          ON k.constraint_schema = tc.constraint_schema \
                         AND k.constraint_name = tc.constraint_name \
                        WHERE tc.constraint_type = 'PRIMARY KEY' \
                          AND tc.table_schema = c.table_schema \
                          AND tc.table_name = c.table_name \
                          AND k.column_name = c.column_name \
                    ) AS primary_key \
             FROM information_schema.columns c \
             WHERE c.table_schema = $1 AND c.table_name = $2 \
             ORDER BY c.ordinal_position",
        )
        .bind(schema)
        .bind(&table.name)
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                Ok(ColumnInfo {
                    name: row.try_get(0)?,
                    data_type: row.try_get(1)?,
                    nullable: row.try_get(2)?,
                    primary_key: row.try_get(3)?,
                })
            })
            .collect()
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let mut builder = crate::schema::Builder::new(self.kind());
        let table = |schema, name| TableRef {
            schema: Some(schema),
            name,
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        let columns = sqlx::query(
            "
            SELECT n.nspname::text, t.relname::text, a.attname::text,
                   pg_catalog.format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
                   EXISTS (SELECT 1 FROM pg_catalog.pg_constraint pk
                           WHERE pk.conrelid = t.oid AND pk.contype = 'p' AND a.attnum = ANY(pk.conkey))
            FROM pg_catalog.pg_class t
            JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
            JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid
            WHERE t.relkind IN ('r','p') AND a.attnum > 0 AND NOT a.attisdropped
              AND n.nspname NOT IN ('pg_catalog','information_schema')
              AND n.nspname !~ '^pg_(toast|temp)'
              AND has_schema_privilege(n.oid, 'USAGE')
              AND has_column_privilege(t.oid, a.attnum, 'SELECT,INSERT,UPDATE,REFERENCES')
            ORDER BY n.nspname, t.relname, a.attnum",
        )
        .fetch_all(&mut *tx)
        .await?;
        for row in columns {
            builder.column(
                table(row.try_get(0)?, row.try_get(1)?),
                ColumnInfo {
                    name: row.try_get(2)?,
                    data_type: row.try_get(3)?,
                    nullable: row.try_get(4)?,
                    primary_key: row.try_get(5)?,
                },
            );
        }
        let links = sqlx::query(
            "
            SELECT sn.nspname::text, s.relname::text, a.attname::text,
                   dn.nspname::text, d.relname::text, b.attname::text, fk.oid::text
            FROM pg_catalog.pg_constraint fk
            JOIN pg_catalog.pg_class s ON s.oid = fk.conrelid
            JOIN pg_catalog.pg_namespace sn ON sn.oid = s.relnamespace
            JOIN pg_catalog.pg_class d ON d.oid = fk.confrelid
            JOIN pg_catalog.pg_namespace dn ON dn.oid = d.relnamespace
            CROSS JOIN LATERAL unnest(fk.conkey, fk.confkey) AS pair(src, dst)
            JOIN pg_catalog.pg_attribute a ON a.attrelid = s.oid AND a.attnum = pair.src
            JOIN pg_catalog.pg_attribute b ON b.attrelid = d.oid AND b.attnum = pair.dst
            WHERE fk.contype = 'f'
              -- PostgreSQL repeats a key for each partition of the referenced table.
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint parent
                              WHERE parent.oid = fk.conparentid AND parent.conrelid = fk.conrelid)
            ORDER BY fk.oid",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for row in links {
            builder.link(
                row.try_get(6)?,
                table(row.try_get(0)?, row.try_get(1)?),
                row.try_get(2)?,
                table(row.try_get(3)?, row.try_get(4)?),
                row.try_get(5)?,
            );
        }
        Ok(builder.finish())
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let mut out = Structure::default();
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        // Views keep their SQL. For tables this returns the text around the columns.
        let row = sqlx::query(
            "
            SELECT c.oid, c.relkind IN ('v','m'),
                   CASE c.relkind WHEN 'v' THEN 'CREATE VIEW ' WHEN 'm' THEN 'CREATE MATERIALIZED VIEW '
                                  WHEN 'f' THEN 'CREATE FOREIGN TABLE '
                                  ELSE CASE c.relpersistence WHEN 'u' THEN 'CREATE UNLOGGED TABLE '
                                       ELSE 'CREATE TABLE ' END END
                   || quote_ident(n.nspname) || '.' || quote_ident(c.relname),
                   CASE WHEN c.relkind IN ('v','m') THEN pg_catalog.pg_get_viewdef(c.oid, true)
                        WHEN c.relkind = 'p' THEN ' PARTITION BY ' || pg_catalog.pg_get_partkeydef(c.oid)
                        WHEN c.relkind = 'f' THEN (
                            SELECT ' SERVER ' || quote_ident(s.srvname) FROM pg_catalog.pg_foreign_table f
                            JOIN pg_catalog.pg_foreign_server s ON s.oid = f.ftserver
                            WHERE f.ftrelid = c.oid)
                        ELSE '' END
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r','p','v','m','f')",
        )
        .bind(table.schema.as_deref().unwrap_or("public"))
        .bind(&table.name)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| structure::missing(table))?;
        let oid: sqlx::postgres::types::Oid = row.try_get(0)?;
        let (view, head, tail): (bool, String, Option<String>) =
            (row.try_get(1)?, row.try_get(2)?, row.try_get(3)?);
        let tail = tail.unwrap_or_default();

        let keys = sqlx::query(
            "
            SELECT conname::text, pg_catalog.pg_get_constraintdef(oid, true), contype IN ('p','u','f'), contype = 'f'
            FROM pg_catalog.pg_constraint WHERE conrelid = $1 AND contype IN ('p','u','f','c','x')
            ORDER BY array_position(ARRAY['p','u','c','x','f'], contype::text), conname",
        )
        .bind(oid)
        .fetch_all(&mut *tx)
        .await?;
        let target = table.sql_name();
        let (mut constraints, mut links) = (Vec::new(), Vec::new());
        for row in keys {
            let (name, detail): (String, String) = (row.try_get(0)?, row.try_get(1)?);
            let constraint = format!("CONSTRAINT {} {detail}", quote_identifier(&name));
            if row.try_get(3)? {
                out.parts
                    .links
                    .push(format!("ALTER TABLE {target} ADD {constraint};"));
                links.push(constraint);
            } else {
                constraints.push(constraint);
            }
            if row.try_get(2)? {
                out.keys.push(Item { name, detail });
            }
        }
        if view {
            out.push_table(&format!("{head} AS\n{tail}"));
        } else {
            // A serial column owns its sequence, so write the shorthand that creates both.
            let mut parts: Vec<String> = sqlx::query_scalar(
                "
                SELECT quote_ident(a.attname) || ' ' ||
                       CASE WHEN x.serial THEN CASE a.atttypid::regtype::text WHEN 'smallint' THEN 'smallserial'
                                               WHEN 'integer' THEN 'serial' ELSE 'bigserial' END
                            ELSE pg_catalog.format_type(a.atttypid, a.atttypmod) END
                       || COALESCE((SELECT ' COLLATE ' || quote_ident(cn.nspname) || '.' || quote_ident(co.collname)
                                    FROM pg_catalog.pg_collation co
                                    JOIN pg_catalog.pg_namespace cn ON cn.oid = co.collnamespace
                                    WHERE co.oid = a.attcollation AND a.attcollation <> t.typcollation), '')
                       || CASE a.attidentity WHEN 'a' THEN ' GENERATED ALWAYS AS IDENTITY'
                                             WHEN 'd' THEN ' GENERATED BY DEFAULT AS IDENTITY' ELSE '' END
                       || CASE WHEN x.serial OR x.value IS NULL THEN ''
                               WHEN a.attgenerated = 's' THEN ' GENERATED ALWAYS AS (' || x.value || ') STORED'
                               WHEN a.attgenerated <> '' THEN ' GENERATED ALWAYS AS (' || x.value || ')'
                               ELSE ' DEFAULT ' || x.value END
                       || CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END
                FROM pg_catalog.pg_attribute a
                JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
                JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                CROSS JOIN LATERAL (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid)) AS v(value)
                CROSS JOIN LATERAL (SELECT v.value, COALESCE(v.value LIKE 'nextval(%'
                    AND a.atttypid IN ('int2'::regtype, 'int4'::regtype, 'int8'::regtype)
                    AND pg_catalog.pg_get_serial_sequence(
                        quote_ident(n.nspname) || '.' || quote_ident(c.relname), a.attname) IS NOT NULL,
                    false)) AS x(value, serial)
                WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
            )
            .bind(oid)
            .fetch_all(&mut *tx)
            .await?;
            let mut free = parts.clone();
            backup_columns(&mut tx, oid, &target, &mut free, &mut out.parts).await?;
            free.extend(constraints.iter().cloned());
            parts.append(&mut constraints);
            parts.append(&mut links);
            out.push_sql(&format!("{}{tail}", structure::create_table(&head, &parts)));
            out.parts.create = format!("{}{tail};", structure::create_table(&head, &free));
            out.rebuilt = true;
        }
        for (sql, triggers) in [
            (
                "
                SELECT c.relname::text, CASE WHEN i.indisunique THEN 'UNIQUE ' ELSE '' END
                       || substring(pg_catalog.pg_get_indexdef(c.oid) FROM ' USING (.*)$'),
                       pg_catalog.pg_get_indexdef(c.oid), NULL
                FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid = i.indexrelid
                WHERE i.indrelid = $1 AND NOT EXISTS (
                    SELECT 1 FROM pg_catalog.pg_constraint k
                    WHERE k.conindid = c.oid AND k.contype IN ('p','u','x'))
                ORDER BY c.relname",
                false,
            ),
            (
                "
                SELECT tgname::text, COALESCE(substring(pg_catalog.pg_get_triggerdef(oid)
                       FROM '((?:BEFORE|AFTER|INSTEAD OF) .*?) ON '), ''),
                       pg_catalog.pg_get_triggerdef(oid, true),
                       (SELECT pg_catalog.pg_get_functiondef(p.oid) FROM pg_catalog.pg_proc p
                        JOIN pg_catalog.pg_language l ON l.oid = p.prolang
                        WHERE p.oid = tgfoid AND l.lanname NOT IN ('internal', 'c'))
                FROM pg_catalog.pg_trigger WHERE tgrelid = $1 AND NOT tgisinternal ORDER BY tgname",
                true,
            ),
        ] {
            for row in sqlx::query(sql).bind(oid).fetch_all(&mut *tx).await? {
                let item = Item {
                    name: row.try_get(0)?,
                    detail: row.try_get(1)?,
                };
                if triggers {
                    // A backup does not have the functions of the database, except these.
                    if let Some(function) = row.try_get::<Option<String>, _>(3)? {
                        out.parts.triggers.push(format!("{};", function.trim()));
                    }
                    out.push_trigger(row.try_get(2)?);
                    out.triggers.push(item);
                } else {
                    out.push_index(row.try_get(2)?);
                    out.indexes.push(item);
                }
            }
        }
        // A partition is a table like the others until it joins its parent, which
        // takes over the indexes that both have.
        let parent = sqlx::query_scalar::<_, String>(
            "
            SELECT 'ALTER TABLE ' || i.inhparent::regclass || ' ATTACH PARTITION ' || $2 || ' '
                   || pg_catalog.pg_get_expr(c.relpartbound, c.oid) || ';'
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_inherits i ON i.inhrelid = c.oid
            WHERE c.oid = $1 AND c.relispartition",
        )
        .bind(oid)
        .bind(&target)
        .fetch_optional(&mut *tx)
        .await?;
        out.parts.after.extend(parent);
        tx.commit().await?;
        Ok(out)
    }

    async fn begin(&self) -> Result<Box<dyn Session>, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let mut conn = self.pool.acquire().await?.detach();
        let backend_pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut conn)
            .await?;
        sqlx::raw_sql("BEGIN").execute(&mut conn).await?;
        Ok(Box::new(Open {
            conn,
            backend_pid,
            pool: self.pool.clone(),
        }))
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let mut tx = self.pool.begin().await?;
        for statement in plan.statements() {
            // Only EditPlan can construct these quoted, single-statement queries.
            let result = sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                .persistent(false)
                .execute(&mut *tx)
                .await?;
            crate::edits::check_count(result.rows_affected())?;
        }
        tx.commit().await?;
        Ok(())
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let pool = self.pool.clone();
        let read_only = self.read_only;
        tokio::spawn(async move {
            let QueryOptions { page_size, cancel } = options;
            let result = run(&pool, &sql, read_only, page_size, &tx, &cancel).await;
            query::report_failure(&tx, result).await;
        });
        cursor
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
        let mut tx = self.pool.begin().await?;
        match copy_all(&mut tx, setup, table, columns, &mut rows, cancel).await {
            Ok(written) => {
                tx.commit().await?;
                Ok(written)
            }
            Err(error) => {
                // The import error matters more than a failed rollback.
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    async fn close(&self) {
        self.pool.close().await;
    }
}

/// Streams the rows through `COPY ... FROM STDIN`: the server parses each
/// value into its column type (dates, enums, numerics...) and it is fast.
async fn copy_all(
    conn: &mut PgConnection,
    setup: Option<String>,
    table: &TableRef,
    columns: &[String],
    rows: &mut mpsc::Receiver<ImportBatch>,
    cancel: &CancellationToken,
) -> Result<u64, DbError> {
    if let Some(setup) = setup {
        // Names in `setup` are quoted with `quote_identifier`.
        sqlx::query(AssertSqlSafe(setup)).execute(&mut *conn).await?;
    }
    let names: Vec<String> = columns.iter().map(|name| quote_identifier(name)).collect();
    let statement = format!(
        "COPY {} ({}) FROM STDIN WITH (FORMAT csv)",
        table.sql_name(),
        names.join(", ")
    );
    let mut copy = conn.copy_in_raw(&statement).await?;
    loop {
        match import::recv_batch(rows, cancel).await {
            Ok(Next::Rows(batch)) => {
                copy.send(import::copy_csv(&batch)).await?;
            }
            Ok(Next::Commit) => return Ok(copy.finish().await?),
            Err(error) => {
                // Ends the COPY so the transaction can be rolled back.
                let _ = copy.abort(error.to_string()).await;
                return Err(error);
            }
        }
    }
}

/// The connection of an open transaction.
struct Open {
    conn: PgConnection,
    backend_pid: i32,
    /// To cancel from another connection.
    pool: PgPool,
}

impl Open {
    async fn command(&mut self, sql: String) -> Result<(), DbError> {
        // Only fixed commands reach this.
        sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut self.conn).await?;
        Ok(())
    }
}

#[async_trait]
impl Session for Open {
    async fn run(
        &mut self,
        sql: &str,
        page_size: usize,
        pages: &PageSender,
        cancel: &CancellationToken,
    ) -> Result<(), DbError> {
        self.command(format!("SAVEPOINT {SAVEPOINT}")).await?;
        let codec = RowCodec {
            // A script cannot be prepared, and here that error aborts the transaction.
            describe: crate::sql::read_only_statement(DriverKind::Postgres, sql).is_ok(),
            ..CODEC
        };
        let never = CancellationToken::new();
        transaction::interruptible(
            query::run_query::<Postgres>(&mut self.conn, sql, page_size, pages, &never, &codec),
            cancel,
            cancel_backend(&self.pool, self.backend_pid),
        )
        .await
    }

    async fn settle(&mut self, keep: bool) -> State {
        let undo = if keep {
            String::new()
        } else {
            format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}; ")
        };
        // Without a transaction there is no savepoint either.
        match self.command(format!("{undo}RELEASE SAVEPOINT {SAVEPOINT}")).await {
            Ok(()) => State::Open,
            Err(_) => State::Over,
        }
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        self.command(if commit { "COMMIT" } else { "ROLLBACK" }.into())
            .await
    }
}

/// Asks the server to abort the statement, from another pooled connection.
/// Best effort: if this fails the statement simply runs to completion.
async fn cancel_backend(pool: &PgPool, backend_pid: i32) {
    let _ = sqlx::query("SELECT pg_cancel_backend($1)")
        .bind(backend_pid)
        .execute(pool)
        .await;
}

async fn run(
    pool: &PgPool,
    sql: &str,
    read_only: bool,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let mut conn = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DbError::Cancelled),
        conn = pool.acquire() => conn?,
    };
    let backend_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await?;

    let result = if read_only {
        let sql = crate::sql::read_only_statement(DriverKind::Postgres, sql)?;
        let mut transaction = conn.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *transaction)
            .await?;
        // Parse on the server to reject hidden batches before streaming in text mode.
        // Dropping the transaction queues rollback, including on error or cancellation.
        let statement = sqlx::SqlSafeStr::into_sql_str(AssertSqlSafe(sql.to_owned()));
        // Parsing can itself wait on a table lock.
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DbError::Cancelled),
            result = async {
                sqlx::Executor::prepare(&mut *transaction, statement).await?;
                query::run_query::<Postgres>(&mut transaction, sql, page_size, tx, cancel, &CODEC).await
            } => result,
        }
    } else {
        query::run_query::<Postgres>(&mut conn, sql, page_size, tx, cancel, &CODEC).await
    };

    if result.as_ref().is_err_and(DbError::is_cancelled) {
        // Dropping the stream only stops reading on our side.
        cancel_backend(pool, backend_pid).await;
    }
    query::end_failed(&mut conn, &result).await;
    result
}

/// Raw SQL uses the simple query protocol, so every value arrives in text
/// format: native types are parsed, everything else is kept as text.
fn decode_row(row: &PgRow) -> Result<Row, DbError> {
    (0..row.len()).map(|index| decode_value(row, index)).collect()
}

fn decode_value(row: &PgRow, index: usize) -> Result<Value, DbError> {
    let raw = row.try_get_raw(index)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = PgKind::of(raw.type_info().name());
    let value = match kind {
        PgKind::Bool => Value::Bool(row.try_get_unchecked(index)?),
        PgKind::Int2 => Value::Int(i64::from(row.try_get_unchecked::<i16, _>(index)?)),
        PgKind::Int4 => Value::Int(i64::from(row.try_get_unchecked::<i32, _>(index)?)),
        PgKind::Int8 => Value::Int(row.try_get_unchecked(index)?),
        PgKind::Float4 => Value::Float(f64::from(row.try_get_unchecked::<f32, _>(index)?)),
        PgKind::Float8 => Value::Float(row.try_get_unchecked(index)?),
        PgKind::Bytea => Value::Bytes(row.try_get_unchecked(index)?),
        PgKind::Other => Value::Text(row.try_get_unchecked(index)?),
    };
    Ok(value)
}

fn rows_affected(result: &PgQueryResult) -> u64 {
    result.rows_affected()
}

enum PgKind {
    Bool,
    Int2,
    Int4,
    Int8,
    Float4,
    Float8,
    Bytea,
    Other,
}

impl PgKind {
    fn of(type_name: &str) -> Self {
        match type_name {
            "BOOL" => Self::Bool,
            "INT2" => Self::Int2,
            "INT4" => Self::Int4,
            "INT8" => Self::Int8,
            "FLOAT4" => Self::Float4,
            "FLOAT8" => Self::Float8,
            "BYTEA" => Self::Bytea,
            _ => Self::Other,
        }
    }
}
