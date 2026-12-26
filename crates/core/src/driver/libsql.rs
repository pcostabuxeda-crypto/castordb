//! libSQL driver, for Turso databases and servers that run `sqld`.
//!
//! It speaks Hrana, the server's JSON protocol over HTTP. The SQL is SQLite's,
//! so the catalog, quoting and edits are the ones of local files. Each script,
//! import or batch of edits has a stream of its own: the server's name for a
//! connection. Closing the socket interrupts the statement that is running.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::{general_purpose::GeneralPurpose, DecodePaddingMode, GeneralPurposeConfig};
use base64::{alphabet, Engine as _};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE, HOST};
use hyper::{Request, StatusCode};
use serde_json::{json, Value as Json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::http::{Connection, Endpoint};
use super::sqlite::catalog;
use super::DatabaseDriver;
use crate::config::{DriverKind, LibSqlConfig};
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::query::{self, PageSender, QueryCursor, QueryOptions};
use crate::structure::Structure;
use crate::types::{ColumnInfo, ColumnMeta, Page, Row, TableInfo, TableRef, Value};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// SQLite's limit is 32,766 values per statement.
const MAX_VALUES: usize = 32_000;
/// The rest of an error page that is not JSON helps nobody.
const MAX_ERROR: usize = 500;
/// The server leaves out the padding.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Driver for libSQL servers.
pub struct LibSqlDriver {
    client: Client,
    label: String,
    read_only: bool,
}

impl LibSqlDriver {
    pub async fn connect(config: &LibSqlConfig) -> Result<Self, DbError> {
        Self::connect_with_access(config, false, None).await
    }

    pub(super) async fn connect_with_access(
        config: &LibSqlConfig,
        read_only: bool,
        tunnel: Option<u16>,
    ) -> Result<Self, DbError> {
        // Report a wrong address or token now, not on first use.
        let client = tokio::time::timeout(CONNECT_TIMEOUT, async {
            let client = Client::open(config, tunnel).await?;
            client.rows("SELECT 1", None).await?;
            Ok::<_, DbError>(client)
        })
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
impl DatabaseDriver for LibSqlDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::LibSql
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        Ok(catalog::tables(&self.client.rows(catalog::TABLES, None).await?))
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let rows = self.client.rows(catalog::COLUMNS, Some(&table.name)).await?;
        Ok(rows.iter().map(|row| catalog::column(row, 0)).collect())
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        let steps = self.client.rows(&command, None).await?.into_iter();
        let steps = steps.map(|row| match &row[..] {
            [Value::Int(id), Value::Int(parent), _, Value::Text(detail)] => {
                Ok((*id, *parent, detail.clone()))
            }
            _ => Err(unexpected()),
        });
        Ok(crate::plan::sqlite(steps.collect::<Result<_, _>>()?))
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let found = self
            .client
            .all(&[catalog::ALL_COLUMNS, catalog::LINKS], None)
            .await?;
        let [columns, links] = &found[..] else {
            return Err(unexpected());
        };
        Ok(catalog::schema(self.kind(), columns, links))
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let found = self.client.all(&catalog::STRUCTURE, Some(&table.name)).await?;
        catalog::structure(table, &found)
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let mut stream = self.client.stream();
        let result = async {
            stream.begin().await?;
            // Only EditPlan can construct these quoted, single-statement queries.
            let statements = plan.statements().iter().map(|sql| json!({ "sql": sql }));
            for affected in stream.transaction(statements.collect()).await? {
                crate::edits::check_count(affected)?;
            }
            stream.commit().await
        }
        .await;
        stream.close().await;
        result
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let client = self.client.clone();
        let read_only = self.read_only;
        tokio::spawn(async move {
            let QueryOptions { page_size, cancel } = options;
            let mut stream = client.stream();
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(DbError::Cancelled),
                result = run(&mut stream, &sql, read_only, page_size, &tx, &cancel) => result,
            };
            if result.is_err() {
                // Interrupts what is still running.
                stream.connection = None;
            }
            // The result does not wait for this, and it also ends a transaction left open.
            query::report_failure(&tx, result).await;
            stream.close().await;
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
        let names: Vec<_> = columns.iter().map(|name| self.kind().quote(name)).collect();
        let insert = format!(
            "INSERT INTO {} ({}) VALUES ",
            table.sql_name_for(self.kind()),
            names.join(", ")
        );
        let mut stream = self.client.stream();
        let result = async {
            stream.begin().await?;
            if let Some(setup) = setup {
                // Names in `setup` are quoted with `DriverKind::quote`.
                stream.transaction(vec![json!({ "sql": setup })]).await?;
            }
            let mut written = 0;
            while let Next::Rows(batch) = import::recv_batch(&mut rows, cancel).await? {
                stream.transaction(inserts(&insert, &batch)?).await?;
                written += batch.len() as u64;
            }
            stream.commit().await?;
            Ok(written)
        }
        .await;
        // Without a commit this undoes everything.
        stream.close().await;
        result
    }

    async fn close(&self) {}
}

/// `INSERT` statements with bound values for a batch of rows.
fn inserts(insert: &str, batch: &[Row]) -> Result<Vec<Json>, DbError> {
    let width = batch.first().map_or(1, Vec::len).max(1);
    batch
        .chunks((MAX_VALUES / width).max(1))
        .map(|rows| {
            let mut args = Vec::with_capacity(rows.len() * width);
            let mut sql = insert.to_owned();
            for (index, row) in rows.iter().enumerate() {
                sql.push_str(if index > 0 { ", (" } else { "(" });
                for (at, value) in row.iter().enumerate() {
                    sql.push_str(if at > 0 { ", " } else { "" });
                    // The server loses the last digit of some numbers in JSON, but not in text.
                    let mut arg = encode(value)?;
                    if let Value::Float(number) = value {
                        sql.push_str("CAST(? AS REAL)");
                        arg = json!({ "type": "text", "value": format!("{number:?}") });
                    } else {
                        sql.push('?');
                    }
                    args.push(arg);
                }
                sql.push(')');
            }
            Ok(json!({ "sql": sql, "args": args, "want_rows": false }))
        })
        .collect()
}

/// Runs a script one statement at a time, because the server takes only one
/// per request. Like the other drivers, it shows the first result set.
async fn run(
    stream: &mut Stream,
    script: &str,
    read_only: bool,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let statements = if read_only {
        let statement = crate::sql::read_only_statement(DriverKind::LibSql, script)?;
        // The server knows better than the first word: `WITH ... DELETE` writes.
        let described = stream
            .pipeline(vec![json!({ "type": "describe", "sql": statement })])
            .await?;
        if described[0]["result"]["is_readonly"] != true {
            return Err(DbError::ReadOnly);
        }
        vec![statement]
    } else {
        crate::params::statements(DriverKind::LibSql, script)
            .into_iter()
            .map(|range| &script[range])
            .collect()
    };
    let page_size = page_size.max(1);
    let mut shown: Option<Arc<[ColumnMeta]>> = None;
    let mut buffer = Vec::new();
    let mut rows_affected: u64 = 0;
    for statement in statements {
        let mut reply = stream.cursor(statement).await?;
        let mut columns = None;
        let mut returns_rows = false;
        let mut finished = false;
        while let Some(mut entry) = reply.next().await? {
            match entry["type"].as_str().unwrap_or_default() {
                "step_begin" => {
                    let found = column_meta(&entry["cols"]);
                    returns_rows = !found.is_empty();
                    if returns_rows && shown.is_none() {
                        columns = Some(Arc::clone(shown.insert(found)));
                    }
                }
                "row" => {
                    let Some(columns) = &columns else { continue };
                    buffer.push(decode_row(&mut entry["row"])?);
                    if buffer.len() >= page_size {
                        let page = Page {
                            columns: Arc::clone(columns),
                            rows: std::mem::take(&mut buffer),
                            done: false,
                            rows_affected: None,
                        };
                        query::send_page(tx, cancel, page).await?;
                    }
                }
                "step_end" => {
                    finished = true;
                    if !returns_rows {
                        let affected = entry["affected_row_count"].as_u64().unwrap_or(0);
                        rows_affected = rows_affected.saturating_add(affected);
                    }
                }
                "step_error" | "error" => return Err(server_error(&entry["error"])),
                _ => {}
            }
        }
        if !finished {
            return Err(DbError::LibSql(
                "The server closed the connection before the last row. Run the query again.".into(),
            ));
        }
    }
    let last = Page {
        columns: shown.unwrap_or_else(|| Arc::from(Vec::new())),
        rows: buffer,
        done: true,
        rows_affected: Some(rows_affected),
    };
    query::send_page(tx, cancel, last).await
}

#[derive(Clone)]
struct Client {
    endpoint: Endpoint,
    headers: HeaderMap,
}

impl Client {
    async fn open(config: &LibSqlConfig, tunnel: Option<u16>) -> Result<Self, DbError> {
        let endpoint = Endpoint::open(
            (&config.host, config.port),
            (config.ssl_mode, config.ca_file.as_deref()),
            tunnel,
            "If this is a server on your own computer, set SSL to disable.",
        )
        .await?;
        let mut headers = HeaderMap::new();
        let host = HeaderValue::from_str(&endpoint.authority())
            .map_err(|_| DbError::InvalidConfig("The host name is not valid.".into()))?;
        headers.insert(HOST, host);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(token) = config.token.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            let mut token = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| DbError::InvalidConfig("The auth token holds invalid characters.".into()))?;
            token.set_sensitive(true);
            headers.insert(AUTHORIZATION, token);
        }
        Ok(Self { endpoint, headers })
    }

    fn stream(&self) -> Stream {
        Stream {
            client: self.clone(),
            baton: None,
            connection: None,
        }
    }

    /// Runs a statement and returns all its rows. Only for small results.
    async fn rows(&self, sql: &str, arg: Option<&str>) -> Result<Vec<Row>, DbError> {
        Ok(self.all(&[sql], arg).await?.pop().unwrap_or_default())
    }

    /// Runs statements that share an argument in a single round trip.
    async fn all(&self, statements: &[&str], arg: Option<&str>) -> Result<Vec<Vec<Row>>, DbError> {
        let args: Vec<_> = arg
            .iter()
            .map(|text| json!({ "type": "text", "value": text }))
            .collect();
        let mut requests: Vec<_> = statements
            .iter()
            .map(|sql| json!({ "type": "execute", "stmt": { "sql": sql, "args": args } }))
            .collect();
        requests.push(json!({ "type": "close" }));
        let mut replies = self.stream().pipeline(requests).await?;
        replies.truncate(statements.len());
        replies
            .iter_mut()
            .map(|reply| match reply["result"]["rows"].as_array_mut() {
                Some(rows) => rows.iter_mut().map(decode_row).collect(),
                None => Err(unexpected()),
            })
            .collect()
    }
}

/// A connection to the database, on the server's side.
struct Stream {
    client: Client,
    /// Names the stream in the next request. A new one comes with every reply.
    // shortcut: a reply can also name another address for the next request. Turso
    // sends none; follow it, without the token, when a server needs it.
    baton: Option<String>,
    connection: Option<Connection>,
}

impl Stream {
    async fn post(&mut self, path: &str, mut body: Json) -> Result<Incoming, DbError> {
        body["baton"] = self.baton.take().into();
        let mut request = Request::post(path)
            .body(Full::new(Bytes::from(body.to_string())))
            .map_err(|error| DbError::Internal(error.to_string()))?;
        request.headers_mut().extend(self.client.headers.clone());
        // Keep the connection: over the internet a TLS handshake takes longer than most statements.
        let reusable = match self.connection.take() {
            Some(mut connection) => connection.sender.ready().await.is_ok().then_some(connection),
            None => None,
        };
        let mut connection = match reusable {
            Some(connection) => connection,
            None => tokio::time::timeout(CONNECT_TIMEOUT, self.client.endpoint.connect())
                .await
                .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??,
        };
        let (head, body) = connection
            .sender
            .send_request(request)
            .await
            .map_err(broken)?
            .into_parts();
        if head.status.is_success() {
            self.connection = Some(connection);
            return Ok(body);
        }
        let body = body
            .collect()
            .await
            .map(|body| body.to_bytes())
            .unwrap_or_default();
        let detail = match serde_json::from_slice::<Json>(&body) {
            Ok(Json::Object(error)) => ["error", "message"]
                .iter()
                .find_map(|key| error.get(*key)?.as_str().map(str::to_owned))
                .unwrap_or_default(),
            _ => String::from_utf8_lossy(&body)
                .trim()
                .chars()
                .take(MAX_ERROR)
                .collect(),
        };
        Err(DbError::LibSql(match head.status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                format!("The server did not accept the auth token. {detail}")
                    .trim_end()
                    .into()
            }
            status if detail.is_empty() => format!("The server answered {status}."),
            status => format!("The server answered {status}: {detail}"),
        }))
    }

    /// Sends requests together and returns their responses, or the first error.
    async fn pipeline(&mut self, requests: Vec<Json>) -> Result<Vec<Json>, DbError> {
        let expected = requests.len();
        let body = self.post("/v3/pipeline", json!({ "requests": requests })).await?;
        let body = body.collect().await.map_err(broken)?.to_bytes();
        let mut reply: Json = serde_json::from_slice(&body).map_err(|_| unexpected())?;
        self.baton = reply["baton"].as_str().map(str::to_owned);
        let Json::Array(results) = reply["results"].take() else {
            return Err(unexpected());
        };
        let responses = results
            .into_iter()
            .map(|mut result| match result["type"].as_str() {
                Some("ok") => Ok(result["response"].take()),
                _ => Err(server_error(&result["error"])),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if responses.len() == expected {
            Ok(responses)
        } else {
            Err(unexpected())
        }
    }

    /// Runs a statement of any size, row by row.
    async fn cursor(&mut self, sql: &str) -> Result<Reply, DbError> {
        let batch = json!({ "batch": { "steps": [{ "stmt": { "sql": sql } }] } });
        let mut reply = Reply {
            body: self.post("/v3/cursor", batch).await?,
            buffer: Vec::new(),
            searched: 0,
            entries: VecDeque::new(),
        };
        let first = reply.next().await?.ok_or_else(unexpected)?;
        self.baton = first["baton"].as_str().map(str::to_owned);
        Ok(reply)
    }

    async fn begin(&mut self) -> Result<(), DbError> {
        self.simple("BEGIN IMMEDIATE").await
    }

    async fn commit(&mut self) -> Result<(), DbError> {
        self.simple("COMMIT").await
    }

    async fn simple(&mut self, sql: &str) -> Result<(), DbError> {
        let request = json!({ "type": "execute", "stmt": { "sql": sql } });
        self.pipeline(vec![request]).await.map(drop)
    }

    /// Runs statements inside the open transaction and returns the rows each
    /// one changed. A failure skips the rest; the caller then closes the stream.
    async fn transaction(&mut self, statements: Vec<Json>) -> Result<Vec<u64>, DbError> {
        // The server ends a transaction that keeps others waiting for too long.
        // What follows would then be saved statement by statement.
        let open = json!({ "type": "not", "cond": { "type": "is_autocommit" } });
        let steps: Vec<_> = statements
            .into_iter()
            .enumerate()
            .map(|(index, stmt)| {
                let condition = match index.checked_sub(1) {
                    Some(previous) => {
                        json!({ "type": "and", "conds": [{ "type": "ok", "step": previous }, open] })
                    }
                    None => open.clone(),
                };
                json!({ "stmt": stmt, "condition": condition })
            })
            .collect();
        let request = json!({ "type": "batch", "batch": { "steps": steps } });
        let replies = self.pipeline(vec![request]).await?;
        let result = &replies[0]["result"];
        if let Some(error) = result["step_errors"]
            .as_array()
            .and_then(|errors| errors.iter().find(|error| !error.is_null()))
        {
            return Err(server_error(error));
        }
        result["step_results"]
            .as_array()
            .ok_or_else(unexpected)?
            .iter()
            .map(|step| {
                step["affected_row_count"].as_u64().ok_or_else(|| {
                    DbError::LibSql(
                        "The server ended the transaction because it took too long. Nothing was saved."
                            .into(),
                    )
                })
            })
            .collect()
    }

    /// Best effort: the server also closes idle streams after a few seconds.
    async fn close(mut self) {
        if self.baton.is_some() {
            let close = self.pipeline(vec![json!({ "type": "close" })]);
            let _ = tokio::time::timeout(CONNECT_TIMEOUT, close).await;
        }
    }
}

/// The entries of a cursor, one JSON object per line.
struct Reply {
    body: Incoming,
    buffer: Vec<u8>,
    /// No line ends before this offset.
    searched: usize,
    entries: VecDeque<Json>,
}

impl Reply {
    async fn next(&mut self) -> Result<Option<Json>, DbError> {
        loop {
            if let Some(entry) = self.entries.pop_front() {
                return Ok(Some(entry));
            }
            let Some(frame) = self.body.frame().await else {
                return Ok(None);
            };
            let Ok(data) = frame.map_err(broken)?.into_data() else {
                continue;
            };
            self.buffer.extend_from_slice(&data);
            let Some(end) = self.buffer[self.searched..].iter().rposition(|&b| b == b'\n') else {
                self.searched = self.buffer.len();
                continue;
            };
            let end = self.searched + end;
            for line in self.buffer[..end].split(|&b| b == b'\n') {
                if !line.is_empty() {
                    let entry = serde_json::from_slice(line).map_err(|_| unexpected())?;
                    self.entries.push_back(entry);
                }
            }
            self.buffer.drain(..=end);
            self.searched = self.buffer.len();
        }
    }
}

fn unexpected() -> DbError {
    DbError::LibSql("The server sent an unexpected reply. Is it a libSQL server?".into())
}

fn broken(error: hyper::Error) -> DbError {
    DbError::LibSql(format!("The connection to the server failed: {error}"))
}

fn server_error(error: &Json) -> DbError {
    let message = error["message"].as_str().unwrap_or("unknown error");
    DbError::LibSql(message.strip_prefix("SQLite error: ").unwrap_or(message).into())
}

fn column_meta(columns: &Json) -> Arc<[ColumnMeta]> {
    let text = |value: &Json| value.as_str().unwrap_or_default().to_owned();
    let columns = columns.as_array().map(Vec::as_slice).unwrap_or_default();
    columns
        .iter()
        .map(|column| ColumnMeta {
            name: text(&column["name"]),
            type_name: text(&column["decltype"]),
        })
        .collect()
}

fn decode_row(row: &mut Json) -> Result<Row, DbError> {
    match row {
        Json::Array(values) => values.iter_mut().map(decode).collect(),
        _ => Err(unexpected()),
    }
}

fn decode(value: &mut Json) -> Result<Value, DbError> {
    let decoded = match value["type"].as_str() {
        Some("null") => Some(Value::Null),
        Some("integer") => value["value"]
            .as_str()
            .and_then(|n| n.parse().ok())
            .map(Value::Int),
        Some("float") => match &value["value"] {
            // JSON has no infinity, and the server does not say which one it was.
            Json::Null => Some(Value::Text("±Infinity".into())),
            number => number.as_f64().map(Value::Float),
        },
        Some("text") => match value["value"].take() {
            Json::String(text) => Some(Value::Text(text)),
            _ => None,
        },
        Some("blob") => value["base64"]
            .as_str()
            .and_then(|text| BASE64.decode(text).ok())
            .map(Value::Bytes),
        _ => None,
    };
    decoded.ok_or_else(unexpected)
}

fn encode(value: &Value) -> Result<Json, DbError> {
    Ok(match value {
        Value::Null => json!({ "type": "null" }),
        Value::Bool(value) => json!({ "type": "integer", "value": i64::from(*value).to_string() }),
        Value::Int(value) => json!({ "type": "integer", "value": value.to_string() }),
        Value::Float(value) if value.is_finite() => json!({ "type": "float", "value": value }),
        Value::Float(_) => {
            return Err(DbError::Import(
                "libSQL's protocol cannot send infinite numbers or NaN. Import the column as text.".into(),
            ))
        }
        Value::Text(text) => json!({ "type": "text", "value": text }),
        Value::Bytes(bytes) => json!({ "type": "blob", "base64": BASE64.encode(bytes) }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_the_round_trip() -> Result<(), DbError> {
        for value in [
            Value::Null,
            Value::Int(i64::MIN),
            Value::Float(-0.1),
            Value::Float(2.0),
            Value::Text("l'\"\\\n\0 ±".into()),
            Value::Bytes(vec![0, 255, 7, 7]),
            Value::Bytes(Vec::new()),
        ] {
            assert_eq!(decode(&mut encode(&value)?)?, value);
        }
        assert_eq!(
            decode(&mut json!({ "type": "blob", "base64": "Cv8" }))?,
            Value::Bytes(vec![10, 255])
        );
        assert!(encode(&Value::Float(f64::INFINITY)).is_err());
        assert!(decode(&mut json!({ "type": "integer", "value": "x" })).is_err());
        Ok(())
    }

    #[test]
    fn inserts_respect_the_limit_of_values() -> Result<(), DbError> {
        let batch = vec![vec![Value::Int(1); 100]; 500];
        let statements = inserts("INSERT INTO t VALUES ", &batch)?;
        let counts: Vec<_> = statements
            .iter()
            .map(|s| s["args"].as_array().map_or(0, Vec::len))
            .collect();
        assert_eq!(counts, [32_000, 18_000]);
        assert_eq!(inserts("INSERT INTO t VALUES ", &[])?, Vec::<Json>::new());
        Ok(())
    }
}
