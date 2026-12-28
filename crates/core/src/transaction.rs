//! A transaction that the user opens, runs queries in and ends by hand.
//!
//! It keeps one connection, so its queries run one after another. Each run is
//! all or nothing: if it fails or is cancelled, a savepoint undoes that run and
//! keeps the earlier ones. DuckDB has no savepoints: there, an error ends the
//! transaction. A new run closes the result of the previous one,
//! because the connection cannot serve both.

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{mpsc, Mutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;

use crate::config::DriverKind;
use crate::driver::DatabaseDriver;
use crate::error::DbError;
use crate::query::{self, PageSender, QueryCursor, QueryOptions};
use crate::sql::{self, LexState};

/// How long a rollback waits for the running statement to stop before it
/// closes the connection, which also rolls back.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The savepoint taken before each run.
pub(crate) const SAVEPOINT: &str = "castordb_run";

/// What a run left behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Open,
    /// The script or the server ended the transaction, and another one began by
    /// itself: MySQL and Oracle do this at every `CREATE`, `ALTER` or `DROP`.
    Restarted,
    /// The script or the server ended it.
    Over,
}

/// The connection of an open transaction. Dropping it rolls back.
#[async_trait]
pub trait Session: Send {
    /// Runs a script as [`DatabaseDriver::execute`] does. After `cancel` it
    /// returns once the connection can be used again.
    async fn run(
        &mut self,
        sql: &str,
        page_size: usize,
        pages: &PageSender,
        cancel: &CancellationToken,
    ) -> Result<(), DbError>;

    /// Keeps the last run, or undoes it.
    async fn settle(&mut self, keep: bool) -> State;

    /// Commits or rolls back. The connection is closed afterwards.
    async fn end(&mut self, commit: bool) -> Result<(), DbError>;

    /// After a failed commit, whether it can be tried again.
    async fn is_open(&mut self) -> bool {
        false
    }
}

/// News about the transaction for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Opened,
    /// It could not begin.
    Failed(String),
    /// See [`State::Restarted`]; `failed` if the run that caused it failed.
    Restarted {
        failed: bool,
    },
    /// See [`State::Over`].
    Ended {
        failed: bool,
    },
    Committed,
    RolledBack,
    NotCommitted {
        error: String,
        open: bool,
    },
}

impl Status {
    /// Whether queries run on their own again. If a transaction ends by itself,
    /// they are refused until the user closes it with a rollback: a change must
    /// not be saved because its author had not seen the news.
    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Committed | Self::RolledBack)
    }
}

/// Engines whose transactions last as long as the user wants.
pub fn supported(kind: DriverKind) -> bool {
    // ClickHouse has none, and libSQL servers end the idle ones after seconds.
    !matches!(kind, DriverKind::ClickHouse | DriverKind::LibSql)
}

type Report = Arc<dyn Fn(Status) + Send + Sync>;

#[derive(Default)]
struct Slot {
    /// Empty once the transaction is over.
    session: Option<Box<dyn Session>>,
    /// Why a run was undone after it had shown its first rows.
    late: Option<String>,
}

pub struct Transaction {
    kind: DriverKind,
    slot: Arc<Mutex<Slot>>,
    /// Interrupts the run in progress, whatever it is doing.
    stop: CancellationToken,
    /// Closes the result of the latest run.
    latest: StdMutex<CancellationToken>,
    report: Report,
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Transaction {
    /// Runs sent before the server has answered wait for it.
    pub fn begin(driver: Arc<dyn DatabaseDriver>, report: impl Fn(Status) + Send + Sync + 'static) -> Self {
        let transaction = Self {
            kind: driver.kind(),
            slot: Arc::default(),
            stop: CancellationToken::new(),
            latest: StdMutex::default(),
            report: Arc::new(report),
        };
        let slot = Arc::clone(&transaction.slot).try_lock_owned();
        let report = Arc::clone(&transaction.report);
        tokio::spawn(async move {
            let begun = driver.begin().await;
            report(match (begun, slot) {
                (Ok(session), Ok(mut slot)) => {
                    slot.session = Some(session);
                    Status::Opened
                }
                (Err(error), _) => Status::Failed(error.to_string()),
                (_, Err(error)) => Status::Failed(error.to_string()),
            });
        });
        transaction
    }

    /// Closes the previous result; returns what closes the next one.
    fn supersede(&self) -> CancellationToken {
        let next = CancellationToken::new();
        if let Ok(mut latest) = self.latest.lock() {
            std::mem::replace(&mut *latest, next.clone()).cancel();
        }
        next
    }

    /// Cancelling before the first page undoes the run. Later, it only gives
    /// up the rest of the rows: the script still runs to its end.
    pub fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let run = Run {
            abandonable: abandonable(self.kind, &sql),
            sql,
            options,
            stop: self.stop.clone(),
            superseded: self.supersede(),
            report: Arc::clone(&self.report),
        };
        let slot = Arc::clone(&self.slot);
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = run.options.cancel.cancelled() => Err(DbError::Cancelled),
                _ = run.stop.cancelled() => Err(over()),
                slot = slot.lock_owned() => run.start(slot, &tx).await,
            };
            query::report_failure(&tx, result).await;
        });
        cursor
    }

    /// Waits for the run in progress, then commits.
    pub async fn commit(&self) {
        self.supersede();
        let mut slot = self.slot.lock().await;
        if self.stop.is_cancelled() {
            return;
        }
        let Some(mut session) = slot.session.take() else {
            return;
        };
        if let Some(error) = slot.late.take() {
            slot.session = Some(session);
            return (self.report)(Status::NotCommitted {
                error: format!("a query failed after its first rows and was undone ({error})"),
                open: true,
            });
        }
        let Err(error) = session.end(true).await else {
            return (self.report)(Status::Committed);
        };
        let open = session.is_open().await;
        slot.session = open.then_some(session);
        (self.report)(Status::NotCommitted {
            error: error.to_string(),
            open,
        });
    }

    /// Stops the run in progress. Also closes a transaction that ended by
    /// itself. Closing the connection rolls back too, so
    /// this cannot fail.
    pub async fn rollback(&self) {
        self.stop.cancel();
        let mut slot = self.slot.lock().await;
        if let Some(mut session) = slot.session.take() {
            let _ = tokio::time::timeout(STOP_TIMEOUT, session.end(false)).await;
        }
        (self.report)(Status::RolledBack);
    }
}

fn stopped() -> DbError {
    DbError::InvalidConfig("The rollback stopped this query.".into())
}

fn over() -> DbError {
    DbError::InvalidConfig("The transaction is over, so this did not run. Close it first.".into())
}

/// Whether nothing is lost by stopping `sql` halfway: a query without locks,
/// nor function calls, which could write.
pub(crate) fn abandonable(kind: DriverKind, sql: &str) -> bool {
    sql::read_only_statement(kind, sql).is_ok_and(|statement| {
        !statement.contains('(')
            && !sql::tokenize(statement, &mut LexState::Normal)
                .iter()
                .any(|token| {
                    ["FOR", "INTO", "LOCK", "UPDATE", "INSERT", "DELETE", "MERGE"]
                        .iter()
                        .any(|word| statement[token.range.clone()].eq_ignore_ascii_case(word))
                })
    })
}

struct Run {
    sql: String,
    options: QueryOptions,
    abandonable: bool,
    stop: CancellationToken,
    superseded: CancellationToken,
    report: Report,
}

impl Run {
    async fn start(self, mut slot: OwnedMutexGuard<Slot>, tx: &PageSender) -> Result<(), DbError> {
        let session = slot.session.as_mut().ok_or_else(over)?;
        let cancel = &self.options.cancel;
        let (inner, mut pages) = mpsc::channel(1);
        let interrupt = CancellationToken::new();
        // The user has the first page of the last result, and some page has been thrown away.
        let (mut answered, mut closed) = (false, false);
        let result = {
            let run = session.run(&self.sql, self.options.page_size, &inner, &interrupt);
            tokio::pin!(run);
            let stopped = async {
                self.stop.cancelled().await;
                interrupt.cancel();
                tokio::time::sleep(STOP_TIMEOUT).await;
            };
            tokio::pin!(stopped);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopped => break None,
                    Some(page) = pages.recv() => {
                        // shortcut: a script or a query with function calls is read to its end
                        // even if nobody wants the rest; use server-side cursors if that gets slow.
                        // Between two results the script is still busy, and can be stopped.
                        let busy = page.as_ref().is_ok_and(|page| page.complete && !page.done);
                        tokio::select! {
                            biased;
                            _ = self.stop.cancelled() => closed = true,
                            _ = cancel.cancelled() => closed = true,
                            _ = self.superseded.cancelled(), if answered => closed = true,
                            sent = tx.send(page), if !closed => match sent {
                                Ok(()) => answered = !busy,
                                Err(_) => closed = true,
                            },
                        }
                    }
                    _ = cancel.cancelled(), if !interrupt.is_cancelled() && (!answered || self.abandonable) => {
                        interrupt.cancel();
                    }
                    _ = self.superseded.cancelled(),
                        if !interrupt.is_cancelled() && answered && self.abandonable =>
                    {
                        interrupt.cancel();
                    }
                    result = &mut run => break Some(result),
                }
            }
        };
        let Some(result) = result else {
            // The server does not answer: dropping the connection rolls back.
            slot.session = None;
            (self.report)(Status::RolledBack);
            return Err(stopped());
        };
        if self.stop.is_cancelled() {
            // `rollback` waits for the slot to end the session.
            return Err(stopped());
        }
        let failed = result.is_err();
        let state = session.settle(!failed).await;
        if state == State::Over {
            slot.session = None;
        }
        match &result {
            Err(error) if answered && !error.is_cancelled() => slot.late = Some(error.to_string()),
            _ => {}
        }
        match state {
            State::Open => {}
            State::Restarted => (self.report)(Status::Restarted { failed }),
            State::Over => (self.report)(Status::Ended { failed }),
        }
        // Whoever comes next need not wait until the last rows are read.
        drop(slot);
        // The last page may still be in the channel.
        if let (Ok(page), false) = (pages.try_recv(), closed) {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {}
                _ = tx.send(page) => {}
            }
        }
        match result {
            Ok(()) | Err(DbError::Cancelled) if closed || failed => Err(DbError::InvalidConfig(
                "A newer query of this transaction closed this result. Run it again to see more rows.".into(),
            )),
            result => result,
        }
    }
}

/// Polls `run` to its end, asking the server to stop it once cancelled, so
/// that no unread answer stays on the connection.
pub(crate) async fn interruptible(
    run: impl Future<Output = Result<(), DbError>>,
    cancel: &CancellationToken,
    interrupt: impl Future<Output = ()>,
) -> Result<(), DbError> {
    tokio::pin!(run);
    tokio::select! {
        biased;
        result = &mut run => return result,
        _ = cancel.cancelled() => interrupt.await,
    }
    let _ = run.await;
    Err(DbError::Cancelled)
}
