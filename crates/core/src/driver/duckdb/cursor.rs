use super::{blocking, session, Anchor};
use crate::{
    query::{self, PageSender},
    sql, ColumnMeta, DbError, DriverKind, Page, QueryCursor, QueryOptions, Value,
};
use duckdb::arrow::{
    array::{
        Array, BinaryArray, BooleanArray, Decimal128Array, Float32Array, Float64Array, Int16Array,
        Int32Array, Int64Array, Int8Array, LargeBinaryArray, StringArray, UInt16Array, UInt32Array,
        UInt64Array, UInt8Array,
    },
    datatypes::DataType,
    util::display::{ArrayFormatter, FormatOptions},
};
use duckdb::core::LogicalTypeId;
use std::sync::Arc;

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
            let formatters = batch
                .columns()
                .iter()
                .map(|c| ArrayFormatter::try_new(c.as_ref(), &format))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| DbError::Internal(e.to_string()))?;
            for row in 0..batch.num_rows() {
                if options.cancel.is_cancelled() {
                    return Err(DbError::Cancelled);
                }
                let values = batch
                    .columns()
                    .iter()
                    .enumerate()
                    .map(|(i, array)| cell(array.as_ref(), &formatters[i], types.get(i), row))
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

// Keep exact decimals, temporal values and nested data in Arrow's text format.
// In particular, never route 128-bit quantities through a float.
fn cell(
    array: &dyn Array,
    formatter: &ArrayFormatter<'_>,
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
        _ => {
            let mut text = String::new();
            formatter
                .value(row)
                .write(&mut text)
                .map_err(|e| DbError::Internal(e.to_string()))?;
            Value::Text(text)
        }
    })
}
