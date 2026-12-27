use super::{blocking, session, Anchor};
use crate::transaction::{self, Session, State};
use crate::{
    query::{self, PageSender},
    sql, ColumnMeta, DbError, DriverKind, Page, QueryCursor, QueryOptions, Value,
};
use async_trait::async_trait;
use duckdb::arrow::{
    array::{
        Array, ArrayRef, AsArray, BinaryArray, BooleanArray, Decimal128Array, Float32Array, Float64Array,
        Int16Array, Int32Array, Int64Array, Int8Array, LargeBinaryArray, StringArray,
        TimestampMicrosecondArray, UInt16Array, UInt32Array, UInt64Array, UInt8Array,
    },
    datatypes::DataType,
    util::display::{ArrayFormatter, FormatOptions},
};
use duckdb::core::LogicalTypeId;
use duckdb::Connection;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How long a cancelled run has to notice it between two rows.
const GRACE: Duration = Duration::from_millis(200);

pub(super) fn execute(anchor: Anchor, read_only: bool, sql: String, options: QueryOptions) -> QueryCursor {
    let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
    tokio::spawn(async move {
        let cancel = options.cancel.clone();
        let pages = tx.clone();
        let result = blocking(move || {
            let db = session(&anchor)?;
            let handle = db.interrupt_handle();
            let interrupt = tokio::spawn(async move {
                cancel.cancelled().await;
                handle.interrupt();
            });
            let result = stream(&db, read_only, &sql, &options, &pages);
            interrupt.abort();
            result
        })
        .await;
        query::report_failure(&tx, result).await;
    });
    cursor
}

/// The connection of an open transaction.
pub(super) struct Open {
    /// Empty if a run took it and never returned.
    db: Option<Connection>,
    /// The server's number for the transaction.
    id: u64,
    state: State,
}

/// `None` if the transaction is over or can only be rolled back.
fn transaction_id(db: &Connection) -> Option<u64> {
    db.query_row("SELECT txid_current()", [], |row| row.get(0)).ok()
}

impl Open {
    pub(super) fn begin(db: Connection) -> Result<Self, DbError> {
        db.execute_batch("BEGIN TRANSACTION")?;
        let id = db.query_row("SELECT txid_current()", [], |row| row.get(0))?;
        Ok(Self {
            db: Some(db),
            id,
            state: State::Open,
        })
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
        let db = self.db.take().ok_or(DbError::NotConnected)?;
        let (sql, pages, id) = (sql.to_owned(), pages.clone(), self.id);
        let options = QueryOptions {
            page_size,
            cancel: cancel.clone(),
        };
        let (db, open, result) = blocking(move || {
            let (cancel, handle) = (options.cancel.clone(), db.interrupt_handle());
            let interrupt = tokio::spawn(async move {
                cancel.cancelled().await;
                // It would end the transaction, and rows stop without it.
                tokio::time::sleep(GRACE).await;
                handle.interrupt();
            });
            let result = stream(&db, false, &sql, &options, &pages);
            interrupt.abort();
            let kept = match &result {
                Ok(()) => true,
                Err(DbError::Cancelled) => transaction::abandonable(DriverKind::DuckDb, &sql),
                Err(_) => false,
            };
            let open = kept && transaction_id(&db) == Some(id);
            Ok((db, open, result))
        })
        .await?;
        self.db = Some(db);
        self.state = if open { State::Open } else { State::Over };
        result
    }

    /// DuckDB has no savepoints, and an error ends its transactions.
    async fn settle(&mut self, _keep: bool) -> State {
        match self.db {
            Some(_) => self.state,
            None => State::Over,
        }
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let db = self.db.take().ok_or(DbError::NotConnected)?;
        blocking(move || Ok(db.execute_batch(if commit { "COMMIT" } else { "ROLLBACK" })?)).await
    }
}

fn stream(
    db: &duckdb::Connection,
    read_only: bool,
    sql: &str,
    options: &QueryOptions,
    tx: &PageSender,
) -> Result<(), DbError> {
    let sql = if read_only {
        sql::read_only_statement(DriverKind::DuckDb, sql)?
    } else {
        sql
    };
    let size = options.page_size.max(1);
    let mut buffer = Vec::new();
    let mut columns: Option<Arc<[ColumnMeta]>> = None;
    let mut affected = 0u64;
    let send = |columns, rows, done: bool| {
        tokio::runtime::Handle::current().block_on(query::send_page(
            tx,
            &options.cancel,
            Page {
                columns,
                rows,
                done,
                rows_affected: None,
            },
        ))
    };
    let format = FormatOptions::default().with_null("NULL");
    for range in sql::split_statements(sql) {
        if options.cancel.is_cancelled() {
            return Err(DbError::Cancelled);
        }
        let text = &sql[range];
        let first = text
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let mut stmt = db.prepare(text)?;
        // DuckDB exposes a synthetic Count/Success column on commands.
        let command = matches!(
            first.as_str(),
            "CREATE"
                | "DROP"
                | "ALTER"
                | "TRUNCATE"
                | "BEGIN"
                | "COMMIT"
                | "ROLLBACK"
                | "SET"
                | "COPY"
                | "ATTACH"
                | "DETACH"
                | "USE"
                | "INSTALL"
                | "LOAD"
                | "VACUUM"
        );
        let dml = matches!(first.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE");
        if command
            || (dml
                && !sql::tokenize(text, &mut sql::LexState::Normal)
                    .iter()
                    .any(|t| text[t.range.clone()].eq_ignore_ascii_case("RETURNING")))
        {
            affected = affected.saturating_add(stmt.execute([])? as u64);
            continue;
        }
        let types = (0..stmt.column_count())
            .map(|i| stmt.column_logical_type(i).id())
            .collect::<Vec<_>>();
        let mut stream = stmt.stream_arrow([])?;
        if columns.is_some() {
            for batch in stream {
                batch?;
                if options.cancel.is_cancelled() {
                    return Err(DbError::Cancelled);
                }
            }
            continue;
        }
        let schema = stream.get_schema();
        let meta: Arc<[ColumnMeta]> = schema
            .fields()
            .iter()
            .enumerate()
            .map(|(i, f)| ColumnMeta {
                name: f.name().to_owned(),
                type_name: types
                    .get(i)
                    .map(|id| format!("{id:?}").to_ascii_uppercase())
                    .unwrap_or_else(|| f.data_type().to_string()),
            })
            .collect();
        columns = Some(meta.clone());
        for batch in &mut stream {
            let batch = batch?;
            let columns: Vec<_> = batch.columns().iter().map(in_utc).collect();
            let formatters = columns
                .iter()
                .map(|c| {
                    // `nested` writes these, and Arrow would refuse a time zone inside them.
                    let formatter = !c.data_type().is_nested();
                    formatter
                        .then(|| ArrayFormatter::try_new(c.as_ref(), &format))
                        .transpose()
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| DbError::Internal(e.to_string()))?;
            for row in 0..batch.num_rows() {
                if options.cancel.is_cancelled() {
                    return Err(DbError::Cancelled);
                }
                let values = columns
                    .iter()
                    .enumerate()
                    .map(|(i, array)| cell(array.as_ref(), formatters[i].as_ref(), types.get(i), row))
                    .collect::<Result<_, _>>()?;
                buffer.push(values);
                if buffer.len() >= size {
                    send(meta.clone(), std::mem::take(&mut buffer), false)?;
                }
            }
        }
    }
    tokio::runtime::Handle::current().block_on(query::send_page(
        tx,
        &options.cancel,
        Page {
            columns: columns.unwrap_or_default(),
            rows: buffer,
            done: true,
            rows_affected: Some(affected),
        },
    ))
}

/// Arrow does not know zones by name, not even `UTC`. The values are in UTC
/// whatever the name says.
fn in_utc(array: &ArrayRef) -> ArrayRef {
    match (array.data_type(), array.as_any().downcast_ref()) {
        (DataType::Timestamp(_, Some(_)), Some(times)) => {
            let times: &TimestampMicrosecondArray = times;
            Arc::new(times.clone().with_timezone("+00:00"))
        }
        _ => Arc::clone(array),
    }
}

// Keep exact decimals, temporal values and nested data in Arrow's text format.
// In particular, never route 128-bit quantities through a float.
fn cell(
    array: &dyn Array,
    formatter: Option<&ArrayFormatter<'_>>,
    logical: Option<&LogicalTypeId>,
    row: usize,
) -> Result<Value, DbError> {
    // Arrow's NullArray has no validity buffer, so is_null alone misses a bare SELECT NULL.
    if matches!(array.data_type(), DataType::Null) || array.is_null(row) {
        return Ok(Value::Null);
    }
    macro_rules! read {
        ($ty:ty) => {
            array
                .as_any()
                .downcast_ref::<$ty>()
                .ok_or_else(|| DbError::Internal("DuckDB result type changed.".into()))?
                .value(row)
        };
    }
    Ok(match array.data_type() {
        DataType::Boolean => Value::Bool(read!(BooleanArray)),
        DataType::Int8 => Value::Int(read!(Int8Array).into()),
        DataType::Int16 => Value::Int(read!(Int16Array).into()),
        DataType::Int32 => Value::Int(read!(Int32Array).into()),
        DataType::Int64 => Value::Int(read!(Int64Array)),
        DataType::UInt8 => Value::Int(read!(UInt8Array).into()),
        DataType::UInt16 => Value::Int(read!(UInt16Array).into()),
        DataType::UInt32 => Value::Int(read!(UInt32Array).into()),
        DataType::UInt64 => {
            let value = read!(UInt64Array);
            i64::try_from(value)
                .map(Value::Int)
                .unwrap_or_else(|_| Value::Text(value.to_string()))
        }
        DataType::Float32 => Value::Float(read!(Float32Array).into()),
        DataType::Float64 => Value::Float(read!(Float64Array)),
        DataType::Utf8 => Value::Text(read!(StringArray).to_owned()),
        DataType::Binary => Value::Bytes(read!(BinaryArray).to_vec()),
        DataType::LargeBinary => Value::Bytes(read!(LargeBinaryArray).to_vec()),
        DataType::Decimal128(_, _) if matches!(logical, Some(LogicalTypeId::UHugeint)) => {
            Value::Text((read!(Decimal128Array) as u128).to_string())
        }
        DataType::List(_) | DataType::FixedSizeList(..) | DataType::Struct(_) | DataType::Map(..) => {
            let mut text = String::new();
            nested(array, row, &mut text)?;
            Value::Text(text)
        }
        _ => {
            let mut text = String::new();
            formatter
                .ok_or_else(|| DbError::Internal("DuckDB result type changed.".into()))?
                .value(row)
                .write(&mut text)
                .map_err(|e| DbError::Internal(e.to_string()))?;
            Value::Text(text)
        }
    })
}

/// Writes a list, struct or map as DuckDB's own text, which it can read back:
/// `['a,b', NULL]`. Arrow leaves the quotes out, so one text became two.
fn nested(array: &dyn Array, row: usize, out: &mut String) -> Result<(), DbError> {
    if matches!(array.data_type(), DataType::Null) || array.is_null(row) {
        out.push_str("NULL");
        return Ok(());
    }
    let list = match array.data_type() {
        DataType::List(_) => array.as_list::<i32>().value(row),
        DataType::FixedSizeList(..) => array.as_fixed_size_list().value(row),
        DataType::Struct(_) => {
            let fields = array.as_struct();
            out.push('{');
            for (index, (name, column)) in fields.column_names().iter().zip(fields.columns()).enumerate() {
                out.push_str(if index > 0 { ", " } else { "" });
                quote(name, out);
                out.push_str(": ");
                nested(column, row, out)?;
            }
            out.push('}');
            return Ok(());
        }
        DataType::Map(..) => {
            let entries = array.as_map().value(row);
            out.push('{');
            for index in 0..entries.len() {
                out.push_str(if index > 0 { ", " } else { "" });
                nested(entries.column(0), index, out)?;
                out.push('=');
                nested(entries.column(1), index, out)?;
            }
            out.push('}');
            return Ok(());
        }
        DataType::Binary | DataType::LargeBinary => {
            let bytes = match array.data_type() {
                DataType::Binary => array.as_binary::<i32>().value(row),
                _ => array.as_binary::<i64>().value(row),
            };
            let text: String = bytes.iter().map(|byte| format!("\\x{byte:02X}")).collect();
            quote(&text, out);
            return Ok(());
        }
        _ => {
            let array = in_utc(&array.slice(row, 1));
            let formatter = ArrayFormatter::try_new(array.as_ref(), &FormatOptions::default())
                .map_err(|e| DbError::Internal(e.to_string()))?;
            quote(&formatter.value(0).to_string(), out);
            return Ok(());
        }
    };
    out.push('[');
    for index in 0..list.len() {
        out.push_str(if index > 0 { ", " } else { "" });
        nested(&list, index, out)?;
    }
    out.push(']');
    Ok(())
}

/// Quotes text that DuckDB would not read back as it is.
fn quote(text: &str, out: &mut String) {
    if text.is_empty()
        || text.eq_ignore_ascii_case("null")
        || text.trim() != text
        || text.contains(|c| "[]{}(),:=\"'\\".contains(c))
    {
        out.push('\'');
        out.push_str(&text.replace('\\', "\\\\").replace('\'', "\\'"));
        out.push('\'');
    } else {
        out.push_str(text);
    }
}
