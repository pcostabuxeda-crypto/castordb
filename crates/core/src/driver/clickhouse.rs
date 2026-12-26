//! ClickHouse driver, over the HTTP interface (port 8123, or 8443 with TLS).
//!
//! sqlx has no ClickHouse driver. HTTP is the interface ClickHouse supports for
//! every client, and its tab-separated format keeps each value as the server
//! prints it. A session shows one database, like MySQL. Protected connections
//! send `readonly = 1`, which the server enforces. Cancelling kills the query.
//!
//! ClickHouse has no transactions and its primary keys may repeat, so this
//! driver does not edit rows, and an import can stay half done.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderMap, HeaderValue, CONNECTION, HOST};
use hyper::Request;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::http::{Connection, Endpoint};
use super::DatabaseDriver;
use crate::activity::{Running, MAX_SQL};
use crate::browse::literal;
use crate::config::{ClickHouseConfig, DriverKind};
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::query::{self, PageSender, QueryCursor, QueryOptions};
use crate::sql::{self, LexState, TokenKind};
use crate::structure::{Item, Structure};
use crate::types::{base_type, ColumnInfo, ColumnMeta, Page, Row, TableInfo, TableKind, TableRef, Value};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const FORMAT: &str = "TabSeparatedWithNamesAndTypes";
/// Import data sent per `INSERT`. Each one writes a part that the server must
/// merge later, so they are large; memory stays flat.
const INSERT_BYTES: usize = 16 * 1024 * 1024;
/// The server reports a late error in the last few KiB of the response.
const MAX_ERROR: usize = 64 * 1024;
/// The server gives up after 30 seconds without being able to send, and no query
/// setting changes that. So while the user looks at a page, keep reading a little.
const READ_AHEAD_EVERY: Duration = Duration::from_secs(10);
/// Linux lets the server send again once a third of its send buffer is free, and
/// that buffer grows to 4 MiB: less than about 1.4 MiB in 30 seconds is not enough.
const READ_AHEAD_BYTES: usize = 1024 * 1024;
/// About ten minutes of waiting. After that the server closes the query.
const MAX_READ_AHEAD: usize = 64 * 1024 * 1024;
/// Tables ClickHouse keeps behind materialized views are not listed.
const VISIBLE: &str = "database = currentDatabase() AND NOT startsWith(name, '.inner')";

/// Driver for ClickHouse.
pub struct ClickHouseDriver {
    client: Client,
    label: String,
    read_only: bool,
}

impl ClickHouseDriver {
    pub async fn connect(config: &ClickHouseConfig) -> Result<Self, DbError> {
        Self::connect_with_access(config, false, None).await
    }

    pub(super) async fn connect_with_access(
        config: &ClickHouseConfig,
        read_only: bool,
        tunnel: Option<u16>,
    ) -> Result<Self, DbError> {
        // Report "wrong password" or "unknown database" now, not on first use.
        let client = tokio::time::timeout(CONNECT_TIMEOUT, Client::open(config, tunnel))
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??;
        Ok(Self {
            client,
            label: config.label(),
            read_only,
        })
    }
}

#[async_trait]
impl DatabaseDriver for ClickHouseDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::ClickHouse
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn running_queries(&self) -> Result<Vec<Running>, DbError> {
        let sql = format!(
            "SELECT query_id, user, current_database, \
               arrayStringConcat(arrayFilter(part -> part != '', \
                 [if(client_name = '', http_user_agent, client_name), \
                  replaceOne(toString(address), '::ffff:', '')]), ' · '), \
               toString(elapsed), substringUTF8(query, 1, {MAX_SQL}) \
             FROM system.processes WHERE is_initial_query AND query_id != queryID() ORDER BY elapsed DESC"
        );
        let rows = self.client.rows(&sql).await?;
        Ok(rows
            .iter()
            .map(|row| Running {
                id: text(row, 0),
                user: text(row, 1),
                database: text(row, 2),
                client: text(row, 3),
                seconds: text(row, 4).parse().unwrap_or_default(),
                state: String::new(),
                sql: text(row, 5),
            })
            .collect())
    }

    async fn stop_query(&self, id: &str) -> Result<(), DbError> {
        let id = literal(DriverKind::ClickHouse, id).map_err(|_| DbError::Finished)?;
        let killed = self
            .client
            .rows(&format!("KILL QUERY WHERE query_id = {id} ASYNC"))
            .await?;
        if killed.is_empty() {
            Err(DbError::Finished)
        } else {
            Ok(())
        }
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        let sql = format!(
            "SELECT name, engine LIKE '%View' FROM system.tables \
             WHERE {VISIBLE} AND NOT is_temporary ORDER BY name"
        );
        let rows = self.client.rows(&sql).await?;
        Ok(rows
            .iter()
            .map(|row| TableInfo {
                table: table_ref(text(row, 0)),
                kind: if flag(row, 1) {
                    TableKind::View
                } else {
                    TableKind::Table
                },
            })
            .collect())
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let sql = format!(
            "SELECT name, type, is_in_primary_key FROM system.columns \
             WHERE database = currentDatabase() AND table = {} ORDER BY position",
            name_literal(table)?
        );
        let rows = self.client.rows(&sql).await?;
        Ok(rows.iter().map(|row| column_info(row, 0)).collect())
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        // The planner may evaluate scalar subqueries: keep the server read-only.
        let mut reply = self.client.send(command, &self.client.protected()).await?;
        reply.columns().await?;
        let row = reply.row().await?.unwrap_or_default();
        crate::plan::clickhouse(&text(&row, 0))
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let sql = format!(
            "SELECT table, name, type, is_in_primary_key FROM system.columns \
             WHERE database = currentDatabase() AND table IN \
                   (SELECT name FROM system.tables WHERE {VISIBLE} AND engine NOT LIKE '%View') \
             ORDER BY table, position"
        );
        let mut builder = crate::schema::Builder::new(self.kind());
        for row in self.client.rows(&sql).await? {
            builder.column(table_ref(text(&row, 0)), column_info(&row, 1));
        }
        Ok(builder.finish())
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let name = name_literal(table)?;
        let create = format!("SHOW CREATE TABLE {}", table.sql_name_for(self.kind()));
        let keys = format!(
            "SELECT primary_key, sorting_key, partition_key, database FROM system.tables \
             WHERE database = currentDatabase() AND name = {name}"
        );
        let indexes = format!(
            "SELECT name, type_full, expr, granularity FROM system.data_skipping_indices \
             WHERE database = currentDatabase() AND table = {name} ORDER BY name"
        );
        let computed = format!(
            "SELECT name FROM system.columns WHERE database = currentDatabase() \
             AND table = {name} AND default_kind IN ('MATERIALIZED', 'ALIAS')"
        );
        let (create, computed, keys, indexes) = tokio::try_join!(
            self.client.rows(&create),
            self.client.rows(&computed),
            self.client.rows(&keys),
            self.client.rows(&indexes)
        )?;
        let mut out = Structure::default();
        for row in &create {
            out.push_table(&text(row, 0));
        }
        out.parts.computed = computed.iter().map(|row| text(row, 0)).collect();
        for row in &keys {
            // `CREATE TABLE database.name` would ignore the database it is run in.
            let database = text(row, 3);
            let create = &mut out.parts.create;
            let head = create.lines().next().map_or(0, str::len);
            let found = [format!(" {database}."), format!(" `{database}`.")]
                .iter()
                .find_map(|name| Some((create[..head].find(name)?, name.len())));
            if let Some((at, len)) = found {
                create.replace_range(at + 1..at + len, "");
            }
            let (primary, sorting, partition) = (text(row, 0), text(row, 1), text(row, 2));
            // The sorting key is the primary key unless the table says otherwise.
            let sorting = if sorting == primary {
                String::new()
            } else {
                sorting
            };
            for (name, clause, columns) in [
                ("primary", "PRIMARY KEY", primary),
                ("sorting", "ORDER BY", sorting),
                ("partition", "PARTITION BY", partition),
            ] {
                if !columns.is_empty() {
                    out.keys.push(Item {
                        name: name.into(),
                        detail: format!("{clause} ({columns})"),
                    });
                }
            }
        }
        out.indexes = indexes
            .iter()
            .map(|row| Item {
                name: text(row, 0),
                detail: format!("{} ({}) GRANULARITY {}", text(row, 1), text(row, 2), text(row, 3)),
            })
            .collect();
        Ok(out)
    }

    async fn apply_edits(&self, _plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        Err(if self.read_only {
            DbError::ReadOnly
        } else {
            DbError::Edit(crate::edits::NO_CLICKHOUSE_EDITS)
        })
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let client = self.client.clone();
        let read_only = self.read_only;
        tokio::spawn(async move {
            let QueryOptions { page_size, cancel } = options;
            let result = run(&client, &sql, read_only, page_size, &tx, &cancel).await;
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
        let name = table.sql_name_for(self.kind());
        let created = setup.is_some();
        if let Some(setup) = setup {
            // Names in `setup` are quoted with `DriverKind::quote`.
            self.client.rows(&setup).await?;
        }
        let mut written = 0;
        let result = async {
            let insert = self.insert(table, columns).await?;
            self.insert_all(&insert, &mut rows, cancel, &mut written).await
        }
        .await;
        match result {
            Ok(()) => Ok(written),
            Err(error) => {
                if created {
                    // The import error matters more than a failed cleanup.
                    let _ = self.client.rows(&format!("DROP TABLE {name}")).await;
                } else if written > 0 {
                    return Err(DbError::Import(format!(
                        "{error}. {written} rows were already added to {}: ClickHouse has no \
                         transactions, so they stay there.",
                        table.display_name()
                    )));
                }
                Err(error)
            }
        }
    }

    async fn close(&self) {}
}

impl ClickHouseDriver {
    /// The statement that reads the rows. The server loses the last digit of some
    /// floats when it reads them from the data, but not when it converts a text.
    async fn insert(&self, table: &TableRef, columns: &[String]) -> Result<String, DbError> {
        let quote = |name: &String| self.kind().quote(name);
        let names = columns.iter().map(quote).collect::<Vec<_>>().join(", ");
        let insert = format!("INSERT INTO {} ({names})", table.sql_name_for(self.kind()));
        // Old servers do not have the setting, and refuse those they do not know.
        let types = self
            .client
            .rows(&format!(
                "SELECT name, type FROM system.columns WHERE database = currentDatabase() AND table = {} \
                 AND (SELECT count() FROM system.settings WHERE name = 'precise_float_parsing') > 0",
                name_literal(table)?
            ))
            .await?;
        let of = |name: &String| types.iter().find(|row| text(row, 0) == *name);
        let types: Option<Vec<_>> = columns.iter().map(|name| Some(text(of(name)?, 1))).collect();
        let is_float = |data_type: &str| data_type.trim_start_matches("Nullable(").starts_with("Float");
        let Some(types) = types.filter(|types| types.iter().any(|it| is_float(it))) else {
            return Ok(format!("{insert} FORMAT TabSeparated"));
        };
        let (mut values, mut input) = (Vec::new(), Vec::new());
        for (at, data_type) in types.iter().enumerate() {
            if is_float(data_type) {
                values.push(format!("CAST(c{at} AS {data_type})"));
                input.push(format!("c{at} Nullable(String)"));
            } else {
                values.push(format!("c{at}"));
                input.push(format!("c{at} {data_type}"));
            }
        }
        let input = literal(self.kind(), &input.join(", ")).map_err(|error| DbError::Import(error.into()))?;
        Ok(format!(
            "{insert} SELECT {} FROM input({input}) SETTINGS precise_float_parsing = 1 FORMAT TabSeparated",
            values.join(", ")
        ))
    }

    /// `written` counts the rows the server has confirmed.
    async fn insert_all(
        &self,
        insert: &str,
        rows: &mut mpsc::Receiver<ImportBatch>,
        cancel: &CancellationToken,
        written: &mut u64,
    ) -> Result<(), DbError> {
        let settings = [
            ("query", insert),
            // An empty field in a column that is not Nullable is an error, not a silent 0.
            ("input_format_null_as_default", "0"),
            // Accepts the `T` separator, minutes without seconds and time zones.
            ("date_time_input_format", "best_effort"),
            // Replicated tables would silently skip a file imported twice.
            ("insert_deduplicate", "0"),
        ];
        let (mut data, mut pending) = (Vec::new(), 0);
        loop {
            let next = import::recv_batch(rows, cancel).await?;
            let last = matches!(next, Next::Commit);
            if let Next::Rows(batch) = next {
                pending += batch.len() as u64;
                batch.iter().for_each(|row| encode_row(row, &mut data));
            }
            if pending > 0 && (last || data.len() >= INSERT_BYTES) {
                let body = Bytes::from(std::mem::take(&mut data));
                self.client.send(body, &settings).await?.finish().await?;
                *written += std::mem::take(&mut pending);
            }
            if last {
                return Ok(());
            }
        }
    }
}

fn table_ref(name: String) -> TableRef {
    TableRef { schema: None, name }
}

fn name_literal(table: &TableRef) -> Result<String, DbError> {
    literal(DriverKind::ClickHouse, &table.name).map_err(|error| DbError::InvalidConfig(error.into()))
}

fn text(row: &Row, index: usize) -> String {
    row.get(index)
        .map(|value| value.to_text().into_owned())
        .unwrap_or_default()
}

fn flag(row: &Row, index: usize) -> bool {
    matches!(row.get(index), Some(Value::Int(1)))
}

/// `name, type, is_in_primary_key` starting at column `at`.
fn column_info(row: &Row, at: usize) -> ColumnInfo {
    let data_type = text(row, at + 1);
    ColumnInfo {
        name: text(row, at),
        nullable: data_type
            .trim_start_matches("LowCardinality(")
            .starts_with("Nullable("),
        data_type,
        primary_key: flag(row, at + 2),
    }
}

/// Runs a script one statement at a time, because the server takes only one
/// per request. Like the other drivers, it shows the first result set.
async fn run(
    client: &Client,
    script: &str,
    read_only: bool,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let statements = if read_only {
        vec![sql::read_only_statement(DriverKind::ClickHouse, script)?]
    } else {
        split(script)
    };
    if let [statement] = statements[..] {
        if needs_session(statement) {
            return Err(DbError::InvalidConfig(
                "ClickHouse runs each request on its own, so this would have no effect. \
                 Run it together with the statements that need it."
                    .into(),
            ));
        }
    }
    let id = unique_id();
    let work = async {
        let page_size = page_size.max(1);
        let mut shown: Option<Arc<[ColumnMeta]>> = None;
        let mut buffer = Vec::new();
        let mut rows_affected: u64 = 0;
        // A session keeps SET, USE and temporary tables for the rest of the script.
        let session = ("session_id", id.as_str());
        let in_session = statements.len() > 1;
        if in_session {
            // Naming the database in every request would undo the script's own USE.
            let database = DriverKind::ClickHouse.quote(&client.target.database);
            client.request(format!("USE {database}"), &[session]).await?;
        }
        for (index, statement) in statements.iter().enumerate() {
            let query_id = format!("{id}-{index}");
            let mut settings = if read_only { client.protected() } else { Vec::new() };
            settings.push(("query_id", &query_id));
            let mut reply = if in_session {
                settings.push(session);
                client.request(statement.to_string(), &settings).await?
            } else {
                client.send(statement.to_string(), &settings).await?
            };
            rows_affected = rows_affected.saturating_add(reply.written);
            let (Some(columns), None) = (reply.columns().await?, &shown) else {
                reply.finish().await?;
                continue;
            };
            shown = Some(Arc::clone(&columns));
            while let Some(row) = reply.row().await? {
                buffer.push(row);
                if buffer.len() >= page_size {
                    let page = Page {
                        columns: Arc::clone(&columns),
                        rows: std::mem::take(&mut buffer),
                        done: false,
                        rows_affected: None,
                    };
                    let mut sending = std::pin::pin!(query::send_page(tx, cancel, page));
                    loop {
                        tokio::select! {
                            biased;
                            sent = &mut sending => break sent?,
                            () = reply.read_ahead() => {}
                        }
                    }
                }
            }
        }
        let last = Page {
            columns: shown.unwrap_or_else(|| Arc::from(Vec::new())),
            rows: buffer,
            done: true,
            rows_affected: Some(rows_affected),
        };
        query::send_page(tx, cancel, last).await
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DbError::Cancelled),
        result = work => result,
    };
    match result {
        Err(DbError::Cancelled) => {
            // Best effort: if this fails the statement simply runs to completion.
            let kill = format!("KILL QUERY WHERE startsWith(query_id, '{id}-') ASYNC");
            let _ = client.rows(&kill).await;
            Err(DbError::Cancelled)
        }
        Err(DbError::ClickHouse(message)) if read_only && message.contains("(READONLY)") => {
            Err(DbError::ReadOnly)
        }
        result => result,
    }
}

/// The statements of a script. The data of `INSERT ... FORMAT CSV` can contain
/// anything, so it takes the rest of the script, as in `clickhouse-client`.
fn split(script: &str) -> Vec<&str> {
    let mut statements = Vec::new();
    for piece in crate::params::statements(DriverKind::ClickHouse, script) {
        if has_inline_data(&script[piece.clone()]) {
            statements.push(script[piece.start..].trim());
            break;
        }
        statements.push(&script[piece]);
    }
    statements
}

/// The words of a statement in upper case, without comments.
fn words(statement: &str) -> impl Iterator<Item = String> + '_ {
    sql::tokenize(statement, &mut LexState::Normal)
        .into_iter()
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| statement[token.range].to_ascii_uppercase())
}

fn has_inline_data(statement: &str) -> bool {
    let mut words = words(statement);
    words.next().as_deref() == Some("INSERT")
        && words
            .by_ref()
            .find(|word| matches!(word.as_str(), "FORMAT" | "VALUES" | "SELECT" | "WITH"))
            .as_deref()
            == Some("FORMAT")
        && words.next().is_some_and(|format| format != "VALUES")
}

fn needs_session(statement: &str) -> bool {
    let mut words = words(statement);
    match words.next().as_deref() {
        Some("SET" | "USE") => true,
        Some("CREATE") => matches!(words.next().as_deref(), Some("TEMPORARY")),
        _ => false,
    }
}

fn unique_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("castordb-{:x}-{nanos:x}-{next}", std::process::id())
}

#[derive(Clone)]
struct Client {
    target: Arc<ClickHouseConfig>,
    endpoint: Endpoint,
    headers: HeaderMap,
    /// The account itself is read-only, so it cannot change that setting.
    limited: bool,
}

impl Client {
    async fn open(config: &ClickHouseConfig, tunnel: Option<u16>) -> Result<Self, DbError> {
        let header = |value: &str| {
            HeaderValue::from_str(value).or_else(|_| {
                HeaderValue::from_bytes(value.as_bytes()).map_err(|_| {
                    DbError::InvalidConfig("The user and password cannot contain control characters.".into())
                })
            })
        };
        let endpoint = Endpoint::open(
            (&config.host, config.port),
            (config.ssl_mode, config.ca_file.as_deref()),
            tunnel,
            "ClickHouse usually offers it on 8443.",
        )
        .await?;
        let mut password = header(config.password.as_deref().unwrap_or_default())?;
        password.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(HOST, header(&endpoint.authority())?);
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        headers.insert("x-clickhouse-user", header(&config.user)?);
        headers.insert("x-clickhouse-key", password);

        let mut client = Self {
            target: Arc::new(config.clone()),
            endpoint,
            headers,
            limited: false,
        };
        let rows = client
            .rows("SELECT value != '0' FROM system.settings WHERE name = 'readonly'")
            .await?;
        client.limited = rows.first().is_some_and(|row| flag(row, 0));
        Ok(client)
    }

    /// Settings that make the server refuse writes. An account that is already
    /// read-only does not need them.
    fn protected(&self) -> Vec<(&'static str, &str)> {
        if self.limited {
            Vec::new()
        } else {
            vec![("readonly", "1")]
        }
    }

    /// Runs a statement and returns all its rows. Only for small results.
    async fn rows(&self, sql: &str) -> Result<Vec<Row>, DbError> {
        let mut reply = self.send(sql.to_owned(), &[]).await?;
        let mut rows = Vec::new();
        if reply.columns().await?.is_some() {
            while let Some(row) = reply.row().await? {
                rows.push(row);
            }
        }
        reply.finish().await?;
        Ok(rows)
    }

    async fn send(&self, body: impl Into<Bytes>, settings: &[(&str, &str)]) -> Result<Reply, DbError> {
        let database = ("database", self.target.database.as_str());
        self.request(body, &[settings, &[database]].concat()).await
    }

    // shortcut: every statement opens its own connection, keep idle ones when
    // the TLS handshake shows up in the time of short queries.
    async fn request(&self, body: impl Into<Bytes>, settings: &[(&str, &str)]) -> Result<Reply, DbError> {
        let query = url::form_urlencoded::Serializer::new(String::from("/?"))
            .append_pair("default_format", FORMAT)
            .extend_pairs(settings)
            .finish();
        let mut request = Request::post(query)
            .body(Full::new(body.into()))
            .map_err(|error| DbError::Internal(error.to_string()))?;
        request.headers_mut().extend(self.headers.clone());

        let Connection { mut sender, task } = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect())
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??;
        let (head, body) = sender.send_request(request).await.map_err(broken)?.into_parts();
        let header = |name: &str| head.headers.get(name).and_then(|value| value.to_str().ok());
        let mut reply = Reply {
            body,
            buffer: Vec::new(),
            start: 0,
            searched: 0,
            ended: false,
            broken: None,
            literal: false,
            format: header("x-clickhouse-format").map(str::to_owned),
            kinds: Vec::new(),
            written: header("x-clickhouse-summary").map_or(0, written_rows),
            read_ahead_at: Instant::now() + READ_AHEAD_EVERY,
            // Dropped (and so closed) with the reply.
            _connection: task,
        };
        if !head.status.is_success() || header("x-clickhouse-exception-code").is_some() {
            while !reply.ended && reply.buffer.len() < MAX_ERROR {
                reply.fill().await;
            }
            let message = String::from_utf8_lossy(&reply.buffer);
            return Err(DbError::ClickHouse(match clean_message(&message) {
                "" => format!("The server answered {}.", head.status),
                message => message.to_owned(),
            }));
        }
        Ok(reply)
    }
}

fn broken(error: hyper::Error) -> DbError {
    DbError::ClickHouse(format!("The connection to the server failed: {error}"))
}

fn written_rows(summary: &str) -> u64 {
    let summary: serde_json::Value = serde_json::from_str(summary).unwrap_or_default();
    summary["written_rows"]
        .as_str()
        .and_then(|rows| rows.parse().ok())
        .unwrap_or(0)
}

/// The useful part of `Code: 47. DB::Exception: message (NAME) (version ...)`.
fn clean_message(message: &str) -> &str {
    let message = message
        .split_once("DB::Exception: ")
        .map_or(message, |(_, rest)| rest);
    message
        .rfind(" (version ")
        .map_or(message, |end| &message[..end])
        .trim()
}

/// A response read line by line, so that memory stays flat.
struct Reply {
    body: Incoming,
    buffer: Vec<u8>,
    /// Where the next line starts in `buffer`.
    start: usize,
    /// No line ends before this offset.
    searched: usize,
    ended: bool,
    /// The connection closed before the end of the response.
    broken: Option<String>,
    /// A line that looked like an error was a value.
    literal: bool,
    /// `None` when the statement returns nothing.
    format: Option<String>,
    kinds: Vec<Kind>,
    written: u64,
    /// Kept between pages: small ones come from `buffer` and read nothing.
    read_ahead_at: Instant,
    _connection: JoinSet<()>,
}

impl Reply {
    async fn fill(&mut self) {
        self.buffer.drain(..self.start);
        self.searched -= self.start;
        self.start = 0;
        match self.body.frame().await {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    self.buffer.extend_from_slice(data);
                }
            }
            Some(Err(error)) => {
                self.broken = Some(error.to_string());
                self.ended = true;
            }
            None => self.ended = true,
        }
    }

    /// Reads a little after a while. Safe to drop at any point.
    async fn read_ahead(&mut self) {
        tokio::time::sleep_until(self.read_ahead_at).await;
        let goal = (self.buffer.len() - self.start + READ_AHEAD_BYTES).min(MAX_READ_AHEAD);
        while !self.ended && self.buffer.len() - self.start < goal {
            self.fill().await;
        }
        self.read_ahead_at = Instant::now() + READ_AHEAD_EVERY;
    }

    /// Range of the next line in `buffer`, without its line feed.
    async fn line(&mut self) -> Result<Option<std::ops::Range<usize>>, DbError> {
        loop {
            let found = self.buffer[self.searched..].iter().position(|&b| b == b'\n');
            let end = match found {
                Some(at) => self.searched + at,
                None if !self.ended => {
                    self.searched = self.buffer.len();
                    self.fill().await;
                    continue;
                }
                None => self.buffer.len(),
            };
            // An error after the first rows cannot change the HTTP status, so the
            // server writes it here and breaks the connection. Versions before
            // 25.11 leave out the empty line; values never hold a bare \r.
            let line = &self.buffer[self.start..end];
            if !self.literal && (line == b"\r" || line == b"__exception__\r") {
                while !self.ended && self.buffer.len() - self.start < MAX_ERROR {
                    self.searched = self.start;
                    self.fill().await;
                }
                if self.broken.is_none() {
                    self.literal = true;
                }
                if !self.literal {
                    let message = String::from_utf8_lossy(&self.buffer[self.start..]);
                    return Err(DbError::ClickHouse(clean_message(&message).to_owned()));
                }
                self.searched = self.start;
                continue;
            }
            if found.is_none() {
                if let Some(error) = &self.broken {
                    return Err(DbError::ClickHouse(format!(
                        "The server closed the connection before the last row, run the query again: {error}"
                    )));
                }
                if line.is_empty() {
                    return Ok(None);
                }
            }
            let line = self.start..end;
            self.start = (end + 1).min(self.buffer.len());
            self.searched = self.start;
            return Ok(Some(line));
        }
    }

    /// Reads the header; `None` when the statement returns no rows.
    async fn columns(&mut self) -> Result<Option<Arc<[ColumnMeta]>>, DbError> {
        let Some(format) = self.format.clone() else {
            return Ok(None);
        };
        if format != FORMAT {
            // The statement asked for another FORMAT: show its text as it is.
            let column = ColumnMeta {
                name: format,
                type_name: "String".into(),
            };
            return Ok(Some(Arc::from(vec![column])));
        }
        let mut header = [Vec::new(), Vec::new()];
        for line in &mut header {
            let Some(range) = self.line().await? else {
                return Err(DbError::ClickHouse("The server sent no column names.".into()));
            };
            *line = self.buffer[range]
                .split(|&b| b == b'\t')
                .map(|field| String::from_utf8_lossy(&unescape(field)).into_owned())
                .collect();
        }
        let [names, types] = header;
        self.kinds = types.iter().map(|name| Kind::of(name)).collect();
        Ok(Some(
            names
                .into_iter()
                .zip(types)
                .map(|(name, type_name)| ColumnMeta { name, type_name })
                .collect(),
        ))
    }

    async fn row(&mut self) -> Result<Option<Row>, DbError> {
        let Some(range) = self.line().await? else {
            return Ok(None);
        };
        let line = &self.buffer[range];
        if self.kinds.is_empty() {
            return Ok(Some(vec![text_or_bytes(line.to_vec())]));
        }
        let row: Row = line
            .split(|&b| b == b'\t')
            .zip(&self.kinds)
            .map(|(field, kind)| kind.decode(field))
            .collect();
        if row.len() != self.kinds.len() {
            // Old servers write a late error as if it were a row.
            let line = String::from_utf8_lossy(line);
            return Err(DbError::ClickHouse(clean_message(&line).to_owned()));
        }
        Ok(Some(row))
    }

    /// Waits for the end: a late error counts even when nobody reads the rows.
    async fn finish(&mut self) -> Result<(), DbError> {
        while self.line().await?.is_some() {}
        Ok(())
    }
}

/// How the text of a value becomes a [`Value`]. Anything without a lossless
/// equivalent stays as the server prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
    Float,
    Text,
    /// Arrays, maps and tuples: already written as a literal.
    Nested,
}

impl Kind {
    fn of(type_name: &str) -> Self {
        let name = base_type(type_name);
        let digits = |prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|bits: &str| bits.bytes().all(|b| b.is_ascii_digit()))
        };
        if name == "Bool" {
            Self::Bool
        } else if digits("Int") || digits("UInt") {
            Self::Int
        } else if digits("Float") || digits("BFloat") {
            Self::Float
        } else if ["Array(", "Map(", "Tuple("]
            .iter()
            .any(|kind| name.starts_with(kind))
        {
            Self::Nested
        } else {
            Self::Text
        }
    }

    fn decode(self, field: &[u8]) -> Value {
        if field == br"\N" {
            return Value::Null;
        }
        let number = std::str::from_utf8(field).unwrap_or_default();
        let value = match self {
            Self::Bool => number.parse().ok().map(Value::Bool),
            // Wider than 64 bits stays text.
            Self::Int => number.parse().ok().map(Value::Int),
            Self::Float => number.parse().ok().map(Value::Float),
            Self::Text => None,
            Self::Nested => return text_or_bytes(field.to_vec()),
        };
        value.unwrap_or_else(|| text_or_bytes(unescape(field)))
    }
}

/// `String` holds any bytes in ClickHouse.
fn text_or_bytes(bytes: Vec<u8>) -> Value {
    String::from_utf8(bytes).map_or_else(|error| Value::Bytes(error.into_bytes()), Value::Text)
}

fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut bytes = field.iter();
    while let Some(&byte) = bytes.next() {
        out.push(match (byte, byte == b'\\') {
            (_, true) => match bytes.next() {
                Some(b'n') => b'\n',
                Some(b't') => b'\t',
                Some(b'r') => b'\r',
                Some(b'0') => 0,
                Some(b'b') => 8,
                Some(b'f') => 12,
                Some(&other) => other,
                None => b'\\',
            },
            (byte, false) => byte,
        });
    }
    out
}

fn encode_row(row: &Row, out: &mut Vec<u8>) {
    for (index, value) in row.iter().enumerate() {
        if index > 0 {
            out.push(b'\t');
        }
        match value {
            Value::Null => out.extend_from_slice(br"\N"),
            Value::Bytes(bytes) => escape(bytes, out),
            value => escape(value.to_text().as_bytes(), out),
        }
    }
    out.push(b'\n');
}

fn escape(bytes: &[u8], out: &mut Vec<u8>) {
    for &byte in bytes {
        match byte {
            b'\n' => out.extend_from_slice(br"\n"),
            b'\t' => out.extend_from_slice(br"\t"),
            b'\r' => out.extend_from_slice(br"\r"),
            b'\\' => out.extend_from_slice(br"\\"),
            byte => out.push(byte),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_the_tab_separated_format() {
        let row = vec![
            Value::Null,
            Value::Text("a\tb\\N\r\n'\0".into()),
            Value::Bytes(vec![0xff, b'\\', b'\t']),
            Value::Int(-7),
            Value::Bool(true),
        ];
        let mut line = Vec::new();
        encode_row(&row, &mut line);
        assert_eq!(line.pop(), Some(b'\n'));
        assert!(!line.contains(&b'\n') && !line.contains(&b'\r'));
        let kinds = [
            "Nullable(Int8)",
            "String",
            "String",
            "Int64",
            "LowCardinality(Nullable(Bool))",
        ]
        .map(Kind::of);
        let read: Row = line
            .split(|&b| b == b'\t')
            .zip(kinds)
            .map(|(field, kind)| kind.decode(field))
            .collect();
        assert_eq!(read, row);
        assert_eq!(Kind::of("IntervalDay"), Kind::Text);
        assert_eq!(
            Kind::Int.decode(b"18446744073709551615"),
            Value::Text("18446744073709551615".into())
        );
    }

    #[test]
    fn scripts_split_with_clickhouse_quoting() {
        assert_eq!(
            split(
                r"SELECT 'it\'s; 1' ; -- a;b
                    # c;d
                    SELECT $x$;$x$;;"
            ),
            [
                r"SELECT 'it\'s; 1'",
                "-- a;b
                    # c;d
                    SELECT $x$;$x$"
            ]
        );
        let data = "INSERT INTO t FORMAT CSV\n1,\"a;b\"\n2,'";
        assert_eq!(split(&format!("SELECT 1; {data}")), ["SELECT 1", data]);
        assert_eq!(split("INSERT INTO t FORMAT Values (1); SELECT 2").len(), 2);
        assert!(needs_session("/* x */ set a = 1") && needs_session("USE b"));
        assert!(needs_session("CREATE TEMPORARY TABLE t (a Int8)") && !needs_session("CREATE TABLE t"));
    }

    #[test]
    fn errors_keep_only_the_useful_part() {
        assert_eq!(
            clean_message("\r\n__exception__\r\nabc\r\nCode: 395. DB::Exception: boom (X) (version 26.1 (official build))\n9 abc\r\n"),
            "boom (X)"
        );
        assert_eq!(
            clean_message("Port 9000 is for clickhouse-client program\n"),
            "Port 9000 is for clickhouse-client program"
        );
    }
}
