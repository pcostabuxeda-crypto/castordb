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

use crate::config::DriverKind;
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

/// Rows kept of each result that is not the last one of its script.
pub const KEPT_ROWS: usize = 10_000;

/// Rows that all those results can keep between them.
const KEPT_IN_TOTAL: usize = 100_000;

/// Groups the rows of a script into pages, one result after another.
///
/// The server does not run the next statement while a result is open. So only
/// the last one waits for the user to ask for more rows; the others are read at
/// once, up to [`KEPT_ROWS`].
pub(crate) struct Results {
    page_size: usize,
    spare: usize,
    columns: Arc<[ColumnMeta]>,
    rows: Vec<Row>,
    begun: usize,
    reading: Reading,
}

#[derive(Clone, Copy, PartialEq)]
enum Reading {
    Nothing,
    /// The last result, one page at a time.
    Paged,
    /// Another one, up to this many rows.
    Whole(usize),
    /// What is left of it is not kept.
    Cut,
}

impl Results {
    pub fn new(page_size: usize) -> Self {
        Self {
            page_size: page_size.max(1),
            spare: KEPT_IN_TOTAL,
            columns: Arc::default(),
            rows: Vec::new(),
            begun: 0,
            reading: Reading::Nothing,
        }
    }

    pub fn begun(&self) -> usize {
        self.begun
    }

    /// Whether the rows that are left of this result can be skipped.
    pub fn is_cut(&self) -> bool {
        self.reading == Reading::Cut
    }

    /// Starts a result. `last` if no other can follow it. Send the page that this
    /// and the other methods return.
    pub fn begin(&mut self, columns: Arc<[ColumnMeta]>, last: bool) -> Option<Page> {
        let previous = self.close();
        self.begun += 1;
        self.columns = columns;
        self.reading = if last {
            Reading::Paged
        } else {
            Reading::Whole(self.spare.clamp(100, KEPT_ROWS))
        };
        previous
    }

    pub fn push(&mut self, row: Row) -> Option<Page> {
        match self.reading {
            Reading::Paged => {
                self.rows.push(row);
                (self.rows.len() >= self.page_size).then(|| self.page(false))
            }
            Reading::Whole(limit) if self.rows.len() < limit => {
                self.rows.push(row);
                None
            }
            Reading::Whole(_) => {
                self.reading = Reading::Cut;
                Some(Page {
                    cut: true,
                    ..self.page(true)
                })
            }
            Reading::Nothing | Reading::Cut => None,
        }
    }

    /// The statement ended. The last result waits for [`Self::finish`].
    pub fn end_statement(&mut self) -> Option<Page> {
        match self.reading {
            Reading::Paged => None,
            _ => self.close(),
        }
    }

    /// The script ended.
    pub fn finish(mut self, rows_affected: Option<u64>) -> Page {
        Page {
            done: true,
            rows_affected,
            ..self.page(true)
        }
    }

    fn close(&mut self) -> Option<Page> {
        match std::mem::replace(&mut self.reading, Reading::Nothing) {
            Reading::Nothing | Reading::Cut => None,
            Reading::Paged | Reading::Whole(_) => Some(self.page(true)),
        }
    }

    fn page(&mut self, complete: bool) -> Page {
        if self.reading != Reading::Paged {
            self.spare = self.spare.saturating_sub(self.rows.len());
        }
        Page {
            columns: Arc::clone(&self.columns),
            rows: std::mem::take(&mut self.rows),
            result: self.begun.saturating_sub(1),
            complete,
            ..Page::default()
        }
    }
}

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

    /// Columns of the current result, known once its first page has arrived.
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
    pub kind: DriverKind,
    pub decode_row: fn(&DB::Row) -> Result<Row, DbError>,
    pub rows_affected: fn(&DB::QueryResult) -> u64,
    /// Whether to prepare a statement to learn the columns of an empty result.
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
/// work. The affected-row counts of those without a result are added up.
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
    let statements = script(codec.kind, sql);
    // Running arbitrary user SQL is the purpose of a SQL editor, so it is
    // explicitly marked as trusted. `Arc<str>` makes the clones below free.
    let trusted = |sql: &str| AssertSqlSafe(Arc::<str>::from(sql)).into_sql_str();
    let mut results = Results::new(page_size);
    let mut rows_affected: u64 = 0;
    let mut finished = 0;
    // Rows returned by the statement currently executing.
    let mut statement_returned_rows = false;
    // Without rows the server says nothing of the columns.
    let mut empty = Vec::new();

    {
        let mut stream = Executor::fetch_many(&mut *conn, sqlx::raw_sql(trusted(sql)));
        loop {
            let item = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(DbError::Cancelled),
                item = stream.try_next() => item?,
            };
            let last = finished + 1 >= statements.len();
            match item {
                None => break,
                Some(Either::Left(result)) => {
                    // PostgreSQL reports the row count of a SELECT as "affected"
                    // rows: only count statements that returned no rows (DML/DDL).
                    if !statement_returned_rows {
                        rows_affected = rows_affected.saturating_add((codec.rows_affected)(&result));
                        if let Some(statement) = statements.get(finished).filter(|sql| is_query(sql)) {
                            send(tx, cancel, results.begin(Arc::default(), last)).await?;
                            empty.push((results.begun() - 1, *statement));
                        }
                    }
                    statement_returned_rows = false;
                    finished += 1;
                    send(tx, cancel, results.end_statement()).await?;
                }
                Some(Either::Right(row)) => {
                    if !std::mem::replace(&mut statement_returned_rows, true) {
                        let columns = column_meta::<DB>(row.columns());
                        send(tx, cancel, results.begin(columns, last)).await?;
                    }
                    if !results.is_cut() {
                        send(tx, cancel, results.push((codec.decode_row)(&row)?)).await?;
                    }
                }
            }
        }
    }

    // A result without rows still deserves column headers when the
    // engine can describe it (a failure here is not an error for the user).
    if results.begun() == 0 && statements.len() <= 1 {
        empty.push((0, sql));
    }
    let begun = results.begun();
    let mut last = results.finish(Some(rows_affected));
    for (result, statement) in empty.into_iter().filter(|_| codec.describe) {
        let Ok(statement) = Executor::prepare(&mut *conn, trusted(statement)).await else {
            continue;
        };
        let columns = column_meta::<DB>(statement.columns());
        if result + 1 >= begun {
            last.columns = columns;
        } else {
            let page = Page {
                columns,
                result,
                complete: true,
                ..Page::default()
            };
            send_page(tx, cancel, page).await?;
        }
    }
    send_page(tx, cancel, last).await
}

/// The statements of a script, in step with the answers of the server. None if
/// they cannot be told apart: in MySQL, the `;` inside a routine look like its end
/// and a `CALL` can answer more than once.
fn script(kind: DriverKind, sql: &str) -> Vec<&str> {
    let statements: Vec<_> = crate::params::statements(kind, sql)
        .into_iter()
        .map(|range| &sql[range])
        .collect();
    let unclear = |sql: &&str| {
        let mut words = words(sql);
        match words.next() {
            Some(word) if word.eq_ignore_ascii_case("CALL") => true,
            Some(word) if word.eq_ignore_ascii_case("CREATE") => {
                words.any(|word| word.eq_ignore_ascii_case("BEGIN"))
            }
            _ => false,
        }
    };
    if kind == DriverKind::MySql && statements.iter().any(unclear) {
        return Vec::new();
    }
    statements
}

/// Its keywords and names, without comments and strings.
fn words(sql: &str) -> impl Iterator<Item = &str> {
    use crate::sql::{tokenize, LexState, TokenKind};
    tokenize(sql, &mut LexState::Normal)
        .into_iter()
        .filter(|token| matches!(token.kind, TokenKind::Keyword | TokenKind::Identifier))
        .map(|token| &sql[token.range])
}

/// Whether a statement that returned no rows is a query with an empty result.
fn is_query(sql: &str) -> bool {
    let any = |word: &str, of: &[&str]| of.iter().any(|other| word.eq_ignore_ascii_case(other));
    let mut words = words(sql);
    match words.next() {
        Some(first) if any(first, &["SELECT", "VALUES", "TABLE", "SHOW"]) => {
            !words.any(|word| any(word, &["INTO"]))
        }
        Some(first) if any(first, &["WITH"]) => !words.any(|word| any(word, &["INTO", "UPDATE", "DELETE"])),
        _ => false,
    }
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

/// Sends the page that [`Results`] has ready, if any.
pub(crate) async fn send(
    tx: &PageSender,
    cancel: &CancellationToken,
    page: Option<Page>,
) -> Result<(), DbError> {
    match page {
        Some(page) => send_page(tx, cancel, page).await,
        None => Ok(()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Value;

    fn rows(results: &mut Results, count: usize) -> Vec<Page> {
        (0..count)
            .filter_map(|n| results.push(vec![Value::Int(n as i64)]))
            .collect()
    }

    #[test]
    fn only_the_last_result_waits_for_more_rows() {
        let mut results = Results::new(2);
        assert!(results.begin(Arc::default(), false).is_none());
        assert!(rows(&mut results, 5).is_empty());
        let first = results.end_statement().expect("the first result");
        assert_eq!((first.result, first.rows.len()), (0, 5));
        assert!(first.complete && !first.cut && !first.done);

        assert!(results.begin(Arc::default(), true).is_none());
        let pages = rows(&mut results, 3);
        assert_eq!(pages.len(), 1);
        assert!(pages[0].result == 1 && !pages[0].complete);
        assert!(results.end_statement().is_none());
        let last = results.finish(Some(0));
        assert_eq!((last.result, last.rows.len()), (1, 1));
        assert!(last.complete && last.done);
    }

    #[test]
    fn long_results_are_cut_and_share_a_limit() {
        let mut results = Results::new(500);
        results.begin(Arc::default(), false);
        assert!(rows(&mut results, KEPT_ROWS).is_empty());
        let page = rows(&mut results, 2);
        assert_eq!((page.len(), page[0].rows.len()), (1, KEPT_ROWS));
        assert!(page[0].cut && page[0].complete && results.is_cut());
        // Exactly as many rows as it can keep is not a cut result.
        assert!(results.begin(Arc::default(), false).is_none());
        rows(&mut results, KEPT_ROWS);
        assert!(!results.end_statement().expect("page").cut);
        for _ in 0..20 {
            results.begin(Arc::default(), false);
            rows(&mut results, KEPT_ROWS);
            results.end_statement();
        }
        results.begin(Arc::default(), false);
        assert_eq!(rows(&mut results, 200)[0].rows.len(), 100);
    }

    #[test]
    fn statements_keep_in_step_with_the_server() {
        assert_eq!(script(DriverKind::Sqlite, "SELECT 1; -- one\nSELECT 2;").len(), 2);
        assert!(script(
            DriverKind::MySql,
            "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END; SELECT 3"
        )
        .is_empty());
        assert!(script(DriverKind::MySql, "CALL p(); SELECT 3").is_empty());
        assert!(is_query("-- all\nselect 1") && !is_query("UPDATE t SET a = 1"));
        assert!(!is_query("WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a"));
    }
}
