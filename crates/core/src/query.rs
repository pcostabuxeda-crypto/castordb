//! Paged, cancellable query execution.
//!
//! A query runs in its own tokio task (the *producer*) that streams rows from
//! the database and groups them into [`Page`]s. Pages travel through a bounded
//! channel of capacity 1, so the producer only ever runs one page ahead of the
//! consumer: when nobody asks for more rows, the database stream is simply not
//! polled and memory stays flat, whatever the size of the result.

use std::sync::Arc;

use futures_util::TryStreamExt;
use sqlx::{
    AssertSqlSafe, Column, Database, Either, Executor, Row as _, SqlSafeStr, Statement as _, TypeInfo,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::DbError;
use crate::types::{ColumnMeta, Page, Row};

/// Parameters for [`crate::DatabaseDriver::execute`].
#[derive(Debug, Clone)]
pub struct QueryOptions {
    /// Rows per page (clamped to at least 1).
    pub page_size: usize,
    /// Cancelling this token stops the query as soon as possible.
    pub cancel: CancellationToken,
}

impl QueryOptions {
    pub fn new(page_size: usize) -> Self {
        Self {
            page_size,
            cancel: CancellationToken::new(),
        }
    }
}

pub(crate) type PageSender = mpsc::Sender<Result<Page, DbError>>;

/// Consumer side of a running query. Dropping it (or cancelling its token)
/// stops the producer.
#[derive(Debug)]
pub struct QueryCursor {
    pages: mpsc::Receiver<Result<Page, DbError>>,
    cancel: CancellationToken,
    columns: Arc<[ColumnMeta]>,
    finished: bool,
}

impl QueryCursor {
    /// Creates the channel shared by a producer task and its cursor.
    pub(crate) fn channel(cancel: CancellationToken) -> (PageSender, Self) {
        let (tx, rx) = mpsc::channel(1);
        let cursor = Self {
            pages: rx,
            cancel,
            columns: Arc::from(Vec::new()),
            finished: false,
        };
        (tx, cursor)
    }

    /// Waits for the next page. Returns `Ok(None)` once the last page has been
    /// delivered, and `Err(DbError::Cancelled)` if the query was cancelled.
    pub async fn next_page(&mut self) -> Result<Option<Page>, DbError> {
        if self.finished {
            return Ok(None);
        }
        let message = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(DbError::Cancelled),
            message = self.pages.recv() => match message {
                Some(result) => result,
                // The producer vanished without sending a final page.
                None => Err(DbError::Internal("query task stopped unexpectedly".into())),
            },
        };
        match message {
            Ok(page) => {
                self.finished = page.done;
                self.columns = Arc::clone(&page.columns);
                Ok(Some(page))
            }
            Err(error) => {
                self.finished = true;
                Err(error)
            }
        }
    }

    /// Columns of the result set, known once the first page has arrived.
    pub fn columns(&self) -> &Arc<[ColumnMeta]> {
        &self.columns
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for QueryCursor {
    fn drop(&mut self) {
        // Nobody will read further pages: let the producer stop right away.
        self.cancel.cancel();
    }
}

/// Engine-specific pieces needed by the generic [`run_query`] loop.
pub(crate) struct RowCodec<DB: Database> {
    pub decode_row: fn(&DB::Row) -> Result<Row, DbError>,
    pub rows_affected: fn(&DB::QueryResult) -> u64,
    /// Whether to prepare the script to learn the columns of an empty result.
    pub describe: bool,
}

/// Call it when a script ends, before its connection returns to the pool: one
/// that failed after its own `BEGIN` left the transaction open.
pub(crate) async fn end_failed<DB>(conn: &mut sqlx::pool::PoolConnection<DB>, result: &Result<(), DbError>)
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    match result {
        Ok(()) => {}
        // It may still be busy with the script.
        Err(error) if error.is_cancelled() => conn.close_on_drop(),
        // Fails when there is none, which is what we want.
        Err(_) => {
            let _ = Executor::execute(&mut **conn, sqlx::raw_sql("ROLLBACK")).await;
        }
    }
}

/// Runs `sql` on `conn` and sends its rows as pages through `tx`.
///
/// Statements are sent as raw SQL so that scripts with several statements
/// work. Only the first result set that returns rows is shown; the remaining
/// statements are still executed and their affected-row counts are added up.
pub(crate) async fn run_query<DB>(
    conn: &mut DB::Connection,
    sql: &str,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
    codec: &RowCodec<DB>,
) -> Result<(), DbError>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    let page_size = page_size.max(1);
    // Running arbitrary user SQL is the purpose of a SQL editor, so it is
    // explicitly marked as trusted. `Arc<str>` makes the clones below free.
    let sql = AssertSqlSafe(Arc::<str>::from(sql)).into_sql_str();
    let mut columns: Option<Arc<[ColumnMeta]>> = None;
    let mut buffer: Vec<Row> = Vec::with_capacity(page_size);
    let mut rows_affected: u64 = 0;
    let mut first_result_set_closed = false;
    // Rows returned by the statement currently executing.
    let mut statement_returned_rows = false;

    {
        let mut stream = Executor::fetch_many(&mut *conn, sqlx::raw_sql(sql.clone()));
        loop {
            let item = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(DbError::Cancelled),
                item = stream.try_next() => item?,
            };
            match item {
                None => break,
                Some(Either::Left(result)) => {
                    // PostgreSQL reports the row count of a SELECT as "affected"
                    // rows: only count statements that returned no rows (DML/DDL).
                    if !statement_returned_rows {
                        rows_affected = rows_affected.saturating_add((codec.rows_affected)(&result));
                    }
                    statement_returned_rows = false;
                    if columns.is_some() {
                        first_result_set_closed = true;
                    }
                }
                Some(Either::Right(_)) if first_result_set_closed => statement_returned_rows = true,
                Some(Either::Right(row)) => {
                    statement_returned_rows = true;
                    let page_columns =
                        Arc::clone(columns.get_or_insert_with(|| column_meta::<DB>(row.columns())));
                    buffer.push((codec.decode_row)(&row)?);
                    if buffer.len() >= page_size {
                        let rows = std::mem::replace(&mut buffer, Vec::with_capacity(page_size));
                        let page = Page {
                            columns: page_columns,
                            rows,
                            done: false,
                            rows_affected: None,
                        };
                        send_page(tx, cancel, page).await?;
                    }
                }
            }
        }
    }

    // A query that returned no rows still deserves column headers when the
    // engine can describe it (a failure here is not an error for the user).
    let columns = match columns {
        Some(columns) => columns,
        None if !codec.describe => Arc::from(Vec::new()),
        None => match Executor::prepare(&mut *conn, sql).await {
            Ok(statement) => column_meta::<DB>(statement.columns()),
            Err(_) => Arc::from(Vec::new()),
        },
    };

    let last = Page {
        columns,
        rows: buffer,
        done: true,
        rows_affected: Some(rows_affected),
    };
    send_page(tx, cancel, last).await
}

/// Reports a producer failure to the cursor (cancellation needs no report).
pub(crate) async fn report_failure(tx: &PageSender, result: Result<(), DbError>) {
    if let Err(error) = result {
        if !error.is_cancelled() {
            // If the cursor is gone there is nobody left to tell.
            let _ = tx.send(Err(error)).await;
        }
    }
}

pub(crate) async fn send_page(
    tx: &PageSender,
    cancel: &CancellationToken,
    page: Page,
) -> Result<(), DbError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DbError::Cancelled),
        sent = tx.send(Ok(page)) => sent.map_err(|_| DbError::Cancelled),
    }
}

fn column_meta<DB: Database>(columns: &[DB::Column]) -> Arc<[ColumnMeta]> {
    columns
        .iter()
        .map(|column| ColumnMeta {
            name: column.name().to_owned(),
            type_name: column.type_info().name().to_owned(),
        })
        .collect()
}
