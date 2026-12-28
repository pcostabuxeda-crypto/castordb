//! Asynchronous façade used by front-ends.
//!
//! The UI never awaits database work: it sends [`Request`]s through an
//! [`EngineHandle`] and receives [`Event`]s on a channel. Each request is
//! handled by a short-lived tokio task, so a slow query never blocks
//! introspection, cancellation or the UI thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::activity::{self, Running};
use crate::backup;
use crate::config::{ConnectionConfig, DriverKind};
use crate::driver::{self, DatabaseDriver};
use crate::error::DbError;
use crate::export::{self, Output};
use crate::fake;
use crate::import::{self, ImportPlan, ImportProgress};
use crate::permissions::{self, Access, Accounts};
use crate::query::{QueryCursor, QueryOptions};
use crate::routines::{self, Routine};
use crate::sample;
use crate::transaction::{Status, Transaction};
use crate::transfer;
use crate::types::{ColumnInfo, ColumnMeta, Page, Row, TableInfo, TableRef};

/// Identifier chosen by the front-end for each query it runs. Events of stale
/// queries can be recognised and ignored with it.
pub type QueryId = u64;

#[derive(Debug, Clone)]
pub enum Request {
    /// Connects, replacing (and closing) any current connection.
    Connect(ConnectionConfig),
    /// Replace the current connection with a read-only pool.
    ConnectReadOnly(ConnectionConfig),
    /// Creates the sample SQLite database at `path` if it does not exist yet
    /// (see [`crate::sample`]), then connects to it like [`Request::Connect`].
    OpenSample {
        path: PathBuf,
    },
    Disconnect,
    /// Lists tables again (e.g. after running DDL).
    RefreshTables,
    LoadColumns(TableRef),
    Explain {
        id: QueryId,
        sql: String,
    },
    LoadSchema {
        id: QueryId,
    },
    /// Runs `sql` and sends its pages of rows to `pages` instead of the
    /// events, for work that does not belong to a tab. Closing `pages`
    /// cancels the query.
    Stream {
        sql: String,
        pages: mpsc::Sender<Result<Vec<Row>, DbError>>,
    },
    /// Reports the queries running on the server with [`Event::QueriesListed`].
    ListQueries {
        id: QueryId,
    },
    /// Stops a query from that list, whoever started it, unless it has
    /// finished. Refused on read-only connections.
    StopQuery {
        id: QueryId,
        query: Running,
    },
    LoadStructure {
        id: QueryId,
        table: TableRef,
    },
    /// The same, but the answer goes to `reply` instead of the events.
    ReadStructure {
        table: TableRef,
        reply: mpsc::Sender<Result<crate::structure::Structure, DbError>>,
    },
    /// Lists functions and procedures with [`Event::RoutinesListed`].
    ListRoutines {
        id: QueryId,
    },
    /// Lists users and roles with [`Event::AccountsListed`].
    ListAccounts {
        id: QueryId,
    },
    /// Reads what one can do on every table with [`Event::AccessLoaded`].
    LoadAccess {
        id: QueryId,
        account: String,
    },
    /// Reads the code of one with [`Event::RoutineLoaded`].
    LoadRoutine(Routine),
    ApplyEdits {
        id: QueryId,
        plan: Arc<crate::edits::EditPlan>,
    },
    /// Runs `sql`; the first page is sent automatically. Queries are
    /// independent: several can be open at once (one per editor tab).
    Execute {
        id: QueryId,
        sql: String,
    },
    /// Opens a transaction: from now on, [`Request::Execute`] runs in it, one
    /// query at a time. See [`crate::transaction`] and [`Event::Transaction`].
    Begin,
    Commit,
    Rollback,
    /// Asks for the next page of query `id`.
    FetchMore {
        id: QueryId,
    },
    /// Stops query `id` and reports [`Event::QueryCancelled`].
    Cancel {
        id: QueryId,
    },
    /// Stops and forgets query `id` silently (its tab was closed or re-run).
    Release {
        id: QueryId,
    },
    /// Writes these tables and views to `path` as a script that creates them
    /// again, reporting [`Event::Backup`]. [`Request::Cancel`] stops it.
    Backup {
        id: QueryId,
        path: PathBuf,
        tables: Vec<TableInfo>,
    },
    /// Copies tables from the database of `source` to this one, reporting
    /// [`Event::Copy`]. [`Request::Cancel`] stops it.
    Copy {
        id: QueryId,
        source: EngineHandle,
        plan: Arc<transfer::Plan>,
    },
    /// Adds invented rows to a table, reporting [`Event::Fill`].
    /// [`Request::Cancel`] stops it.
    Fill {
        id: QueryId,
        plan: Arc<fake::Plan>,
        rows: u64,
    },
    /// Imports a file as planned, in one transaction. Reports
    /// [`Event::ImportProgress`], then `ImportFinished`, `ImportFailed` or
    /// `ImportCancelled`. [`Request::Cancel`] with the same id stops it.
    Import {
        id: QueryId,
        plan: ImportPlan,
    },
    /// Writes `loaded` rows plus the rest of query `id` (if still open) to
    /// `path` as `output`, reporting [`Event::ExportProgress`] as it goes.
    /// [`Request::Cancel`] with the same id stops it and the query, whose
    /// cursor the export has been reading: it ends with `ExportCancelled`.
    /// Without `rest`, it writes only `loaded` and leaves the query alone.
    Export {
        id: QueryId,
        rest: bool,
        path: PathBuf,
        output: Output,
        columns: Arc<[ColumnMeta]>,
        loaded: Arc<Vec<Row>>,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    Explained {
        id: QueryId,
        result: Result<Arc<[crate::plan::Step]>, String>,
    },
    SchemaLoaded {
        id: QueryId,
        result: Result<Arc<crate::schema::Schema>, String>,
    },
    QueriesListed {
        id: QueryId,
        result: Result<Vec<Running>, String>,
    },
    RoutinesListed {
        id: QueryId,
        result: Result<Vec<Routine>, String>,
    },
    AccountsListed {
        id: QueryId,
        result: Result<Accounts, String>,
    },
    AccessLoaded {
        id: QueryId,
        account: String,
        result: Result<Access, String>,
    },
    RoutineLoaded {
        name: String,
        result: Result<String, String>,
    },
    QueryStopped {
        id: QueryId,
        result: Result<(), String>,
    },
    StructureLoaded {
        id: QueryId,
        result: Result<Arc<crate::structure::Structure>, String>,
    },
    EditsApplied {
        id: QueryId,
        result: Result<(), String>,
    },
    Connected {
        kind: DriverKind,
        label: String,
        tables: Vec<TableInfo>,
    },
    ConnectFailed(String),
    /// Sent just before [`Event::ConnectFailed`] when the SSH server's key is
    /// unknown, so the front-end can show it and let the user trust it.
    HostKeyUnknown {
        host: String,
        fingerprint: String,
    },
    Disconnected,
    /// The sample database is ready (`created` is false if it was reused);
    /// [`Event::Connected`] or [`Event::ConnectFailed`] follows.
    SamplePrepared {
        path: PathBuf,
        created: bool,
        elapsed: Duration,
    },
    Tables(Vec<TableInfo>),
    TablesFailed(String),
    Columns {
        table: TableRef,
        columns: Vec<ColumnInfo>,
    },
    ColumnsFailed {
        table: TableRef,
        error: String,
    },
    /// A page of query `id`. After a page that is `complete` but not `done`, the
    /// next one follows by itself. `Arc` keeps cloning cheap for UI message types.
    Page {
        id: QueryId,
        page: Arc<Page>,
    },
    QueryFailed {
        id: QueryId,
        error: String,
    },
    QueryCancelled {
        id: QueryId,
    },
    Transaction(Status),
    Backup {
        id: QueryId,
        status: backup::Status,
    },
    Copy {
        id: QueryId,
        status: transfer::Status,
    },
    Fill {
        id: QueryId,
        status: fake::Status,
    },
    /// Rows of export `id` written so far.
    ExportProgress {
        id: QueryId,
        rows_written: u64,
    },
    ImportProgress {
        id: QueryId,
        progress: ImportProgress,
    },
    ImportFinished {
        id: QueryId,
        table: TableRef,
        rows: u64,
    },
    /// Nothing was imported: the transaction was rolled back.
    ImportFailed {
        id: QueryId,
        error: String,
    },
    ImportCancelled {
        id: QueryId,
    },
    ExportFinished {
        id: QueryId,
        path: PathBuf,
        rows_written: u64,
        cursor_drained: bool,
        /// Excel cells cut to Excel's 32,767-character limit.
        cells_truncated: u64,
    },
    /// The export stopped and no file was written.
    ExportCancelled {
        id: QueryId,
    },
    ExportFailed {
        id: QueryId,
        error: String,
    },
}

/// Error returned when the engine task is gone.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the database engine has stopped")]
pub struct EngineClosed;

/// Cheap, cloneable sender of requests to the engine.
#[derive(Debug, Clone)]
pub struct EngineHandle {
    requests: mpsc::UnboundedSender<Request>,
}

impl EngineHandle {
    pub fn send(&self, request: Request) -> Result<(), EngineClosed> {
        self.requests.send(request).map_err(|_| EngineClosed)
    }
}

/// Starts the engine on the current tokio runtime.
///
/// The engine stops when every [`EngineHandle`] has been dropped.
pub fn spawn(page_size: usize) -> (EngineHandle, mpsc::UnboundedReceiver<Event>) {
    let (request_tx, request_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let engine = Engine {
        events: event_tx,
        page_size,
        driver: None,
        generation: 0,
        active: HashMap::new(),
        transaction: None,
        imports: HashMap::new(),
        exports: HashMap::new(),
    };
    tokio::spawn(engine.run(request_rx));
    (EngineHandle { requests: request_tx }, event_rx)
}

const OPEN_TRANSACTION: &str = "Commit or roll back the open transaction first.";

/// Rows per page of [`Request::Stream`].
const STREAM_ROWS: usize = 1_000;

type SharedCursor = Arc<Mutex<QueryCursor>>;

struct ActiveQuery {
    cursor: SharedCursor,
    cancel: CancellationToken,
}

/// Results of background tasks that must update engine state.
enum Internal {
    Connected {
        generation: u64,
        result: Result<(Arc<dyn DatabaseDriver>, Vec<TableInfo>), DbError>,
    },
    /// Query `id` delivered its last page, failed, or was drained by an export.
    QueryFinished {
        id: QueryId,
    },
    ImportDone {
        id: QueryId,
    },
    ExportDone {
        id: QueryId,
    },
    Transaction {
        generation: u64,
        status: Status,
    },
}

type InternalSender = mpsc::UnboundedSender<Internal>;

struct Engine {
    events: mpsc::UnboundedSender<Event>,
    page_size: usize,
    driver: Option<Arc<dyn DatabaseDriver>>,
    /// Bumped on every connect, disconnect and new transaction, so that late
    /// results of the previous one are dropped.
    generation: u64,
    /// Open queries, kept so that pages can be fetched on demand.
    active: HashMap<QueryId, ActiveQuery>,
    /// The open transaction, and the number that tells it from earlier ones.
    transaction: Option<(u64, Arc<Transaction>)>,
    /// Running imports, to cancel them.
    imports: HashMap<QueryId, CancellationToken>,
    /// Running exports, to cancel them, and whether they read from a query.
    exports: HashMap<QueryId, (CancellationToken, bool)>,
}

impl Engine {
    async fn run(mut self, mut requests: mpsc::UnboundedReceiver<Request>) {
        let (internal_tx, mut internal_rx) = mpsc::unbounded_channel();
        loop {
            tokio::select! {
                request = requests.recv() => match request {
                    Some(request) => self.handle(request, &internal_tx),
                    None => break,
                },
                Some(internal) = internal_rx.recv() => self.handle_internal(internal),
            }
        }
        self.cancel_all();
        self.transaction = None;
        if let Some(driver) = self.driver.take() {
            driver.close().await;
        }
    }

    fn handle(&mut self, request: Request, internal: &mpsc::UnboundedSender<Internal>) {
        match request {
            Request::Connect(config) => self.connect(config, false, internal.clone()),
            Request::ConnectReadOnly(config) => self.connect(config, true, internal.clone()),
            Request::OpenSample { path } => self.open_sample(path, internal.clone()),
            Request::Disconnect => {
                self.drop_connection();
                self.emit(Event::Disconnected);
            }
            Request::RefreshTables => self.refresh_tables(),
            Request::LoadColumns(table) => self.load_columns(table),
            Request::Explain { id, sql } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => driver.explain(&sql).await.map(Arc::from),
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::Explained {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::LoadSchema { id } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => driver.schema().await.map(Arc::new),
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::SchemaLoaded {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::Stream { sql, pages } => {
                let driver = self.driver.clone();
                tokio::spawn(async move {
                    let Some(driver) = driver else {
                        let _ = pages.send(Err(DbError::NotConnected)).await;
                        return;
                    };
                    // Dropping the cursor cancels the query.
                    let mut cursor = driver.execute(sql, QueryOptions::new(STREAM_ROWS));
                    loop {
                        let page = tokio::select! {
                            _ = pages.closed() => return,
                            page = cursor.next_page() => page,
                        };
                        let Some(page) = page.transpose() else {
                            return;
                        };
                        let failed = page.is_err();
                        if pages.send(page.map(|page| page.rows)).await.is_err() || failed {
                            return;
                        }
                    }
                });
            }
            Request::ListQueries { id } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => driver.running_queries().await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::QueriesListed {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::StopQuery { id, query } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => activity::stop(driver.as_ref(), &query).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::QueryStopped {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::ReadStructure { table, reply } => {
                let driver = self.driver.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => driver.structure(&table).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = reply.send(result).await;
                });
            }
            Request::ListRoutines { id } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => routines::list(driver.as_ref()).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::RoutinesListed {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::ListAccounts { id } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => permissions::accounts(driver.as_ref()).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::AccountsListed {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::LoadAccess { id, account } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => permissions::access(driver.as_ref(), &account).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::AccessLoaded {
                        id,
                        account,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::LoadRoutine(routine) => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => routines::definition(driver.as_ref(), &routine).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::RoutineLoaded {
                        name: routine.name,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::LoadStructure { id, table } => {
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => driver.structure(&table).await.map(Arc::new),
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::StructureLoaded {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::ApplyEdits { id, .. } if self.transaction.is_some() => {
                self.emit(Event::EditsApplied {
                    id,
                    result: Err(OPEN_TRANSACTION.into()),
                });
            }
            Request::Import { id, .. } if self.transaction.is_some() => {
                self.emit(Event::ImportFailed {
                    id,
                    error: OPEN_TRANSACTION.into(),
                });
            }
            Request::Backup { id, .. } if self.transaction.is_some() => {
                let status = backup::Status::Failed(OPEN_TRANSACTION.into());
                self.emit(Event::Backup { id, status });
            }
            Request::Fill { id, .. } if self.transaction.is_some() => {
                let status = fake::Status::Failed(OPEN_TRANSACTION.into());
                self.emit(Event::Fill { id, status });
            }
            Request::Fill { id, plan, rows } => self.fill(id, plan, rows, internal.clone()),
            Request::Copy { id, .. } if self.transaction.is_some() => {
                self.emit(copy_failed(id, OPEN_TRANSACTION.into()));
            }
            Request::Copy { id, source, plan } => self.copy(id, source, plan, internal.clone()),
            Request::Backup { id, path, tables } => self.backup(id, path, tables, internal.clone()),
            Request::Begin => self.begin(internal.clone()),
            Request::Commit => {
                if let Some((_, transaction)) = self.transaction.clone() {
                    tokio::spawn(async move { transaction.commit().await });
                }
            }
            Request::Rollback => {
                if let Some((_, transaction)) = self.transaction.clone() {
                    tokio::spawn(async move { transaction.rollback().await });
                }
            }
            Request::ApplyEdits { id, plan } => {
                // Release the preview's read lock before writing to SQLite.
                if let Some(active) = self.active.remove(&id) {
                    active.cancel.cancel();
                }
                let driver = self.driver.clone();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let result = match driver {
                        Some(driver) => driver.apply_edits(&plan).await,
                        None => Err(DbError::NotConnected),
                    };
                    let _ = events.send(Event::EditsApplied {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            Request::Execute { id, sql } => self.execute(id, sql, internal.clone()),
            Request::FetchMore { id } => {
                if let Some(active) = self.active.get(&id) {
                    tokio::spawn(fetch_page(
                        id,
                        Arc::clone(&active.cursor),
                        self.events.clone(),
                        internal.clone(),
                    ));
                }
            }
            Request::Cancel { id } if self.imports.contains_key(&id) => {
                // The import task reports `ImportCancelled` once rolled back.
                if let Some(cancel) = self.imports.get(&id) {
                    cancel.cancel();
                }
            }
            Request::Import { id, plan } => self.import(id, plan, internal.clone()),
            Request::Cancel { id } if self.exports.contains_key(&id) => {
                if let Some((cancel, reading)) = self.exports.get(&id) {
                    cancel.cancel();
                    // The export read part of the cursor, so the grid cannot load the rest.
                    if let Some(active) = reading.then(|| self.active.remove(&id)).flatten() {
                        active.cancel.cancel();
                    }
                }
            }
            Request::Cancel { id } => {
                if let Some(active) = self.active.remove(&id) {
                    active.cancel.cancel();
                    self.emit(Event::QueryCancelled { id });
                }
            }
            Request::Release { id } => {
                if let Some(active) = self.active.remove(&id) {
                    active.cancel.cancel();
                }
            }
            Request::Export {
                id,
                rest,
                path,
                output,
                columns,
                loaded,
            } => {
                let cursor = self
                    .active
                    .get(&id)
                    .filter(|_| rest)
                    .map(|active| Arc::clone(&active.cursor));
                let events = self.events.clone();
                let progress_events = self.events.clone();
                let progress = move |rows_written| {
                    let _ = progress_events.send(Event::ExportProgress { id, rows_written });
                };
                let internal = internal.clone();
                let cancel = CancellationToken::new();
                self.exports.insert(id, (cancel.clone(), cursor.is_some()));
                tokio::spawn(async move {
                    let reading = cursor.clone();
                    let result =
                        export::export(path.clone(), output, columns, loaded, reading, cancel, progress)
                            .await;
                    let mut unread = None;
                    let event = match result {
                        Ok(summary) => {
                            unread = cursor.filter(|_| summary.cursor_drained);
                            Event::ExportFinished {
                                id,
                                path,
                                rows_written: summary.rows_written,
                                cursor_drained: rest && summary.cursor_drained,
                                cells_truncated: summary.cells_truncated,
                            }
                        }
                        Err(error) if error.is_cancelled() => Event::ExportCancelled { id },
                        Err(error) => Event::ExportFailed {
                            id,
                            error: error.to_string(),
                        },
                    };
                    let _ = internal.send(Internal::ExportDone { id });
                    let _ = events.send(event);
                    if let Some(cursor) = unread {
                        let finished = cursor.lock().await.is_finished();
                        if finished {
                            let _ = internal.send(Internal::QueryFinished { id });
                        } else {
                            // The script has more results.
                            fetch_page(id, cursor, events, internal).await;
                        }
                    }
                });
            }
        }
    }

    fn handle_internal(&mut self, internal: Internal) {
        match internal {
            Internal::Connected { generation, result } => {
                if generation != self.generation {
                    // Superseded by a newer connect/disconnect request.
                    if let Ok((driver, _)) = result {
                        tokio::spawn(async move { driver.close().await });
                    }
                    return;
                }
                match result {
                    Ok((driver, tables)) => {
                        self.emit(Event::Connected {
                            kind: driver.kind(),
                            label: driver.label().to_owned(),
                            tables,
                        });
                        self.driver = Some(driver);
                    }
                    Err(error) => {
                        if let DbError::UnknownHostKey { host, fingerprint } = &error {
                            self.emit(Event::HostKeyUnknown {
                                host: host.clone(),
                                fingerprint: fingerprint.clone(),
                            });
                        }
                        self.emit(Event::ConnectFailed(error.to_string()));
                    }
                }
            }
            Internal::ImportDone { id } => {
                self.imports.remove(&id);
            }
            Internal::ExportDone { id } => {
                self.exports.remove(&id);
            }
            Internal::Transaction { generation, status } => {
                if self
                    .transaction
                    .as_ref()
                    .is_some_and(|(current, _)| *current == generation)
                {
                    if status.is_closed() {
                        self.transaction = None;
                    }
                    self.emit(Event::Transaction(status));
                }
            }
            Internal::QueryFinished { id } => {
                // Finished: nothing left to cancel, just free the cursor.
                self.active.remove(&id);
            }
        }
    }

    /// Creates the sample database if needed, reports it, then connects to it.
    fn open_sample(&mut self, path: PathBuf, internal: InternalSender) {
        self.drop_connection();
        let generation = self.generation;
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = async {
                let outcome = sample::ensure_sample_db(&path).await?;
                let _ = events.send(Event::SamplePrepared {
                    path: path.clone(),
                    created: outcome.created,
                    elapsed: outcome.elapsed,
                });
                let driver = driver::connect(&ConnectionConfig::Sqlite { path }).await?;
                let tables = driver.list_tables().await?;
                Ok::<_, DbError>((driver, tables))
            }
            .await;
            let _ = internal.send(Internal::Connected { generation, result });
        });
    }

    fn connect(
        &mut self,
        config: ConnectionConfig,
        read_only: bool,
        internal: mpsc::UnboundedSender<Internal>,
    ) {
        self.drop_connection();
        let generation = self.generation;
        tokio::spawn(async move {
            let result = async {
                let driver = driver::connect_with_access(&config, read_only).await?;
                let tables = driver.list_tables().await?;
                Ok::<_, DbError>((driver, tables))
            }
            .await;
            // The engine may already be gone; nothing to do then.
            let _ = internal.send(Internal::Connected { generation, result });
        });
    }

    fn drop_connection(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.cancel_all();
        // Dropping it rolls back.
        self.transaction = None;
        if let Some(driver) = self.driver.take() {
            tokio::spawn(async move { driver.close().await });
        }
    }

    fn refresh_tables(&self) {
        let Some(driver) = self.driver.clone() else {
            self.emit(Event::TablesFailed(DbError::NotConnected.to_string()));
            return;
        };
        let events = self.events.clone();
        tokio::spawn(async move {
            let event = match driver.list_tables().await {
                Ok(tables) => Event::Tables(tables),
                Err(error) => Event::TablesFailed(error.to_string()),
            };
            let _ = events.send(event);
        });
    }

    fn load_columns(&self, table: TableRef) {
        let Some(driver) = self.driver.clone() else {
            self.emit(Event::ColumnsFailed {
                table,
                error: DbError::NotConnected.to_string(),
            });
            return;
        };
        let events = self.events.clone();
        tokio::spawn(async move {
            let event = match driver.list_columns(&table).await {
                Ok(columns) => Event::Columns { table, columns },
                Err(error) => Event::ColumnsFailed {
                    table,
                    error: error.to_string(),
                },
            };
            let _ = events.send(event);
        });
    }

    fn execute(&mut self, id: QueryId, sql: String, internal: InternalSender) {
        // Re-using an id replaces (and stops) the query that had it.
        if let Some(previous) = self.active.remove(&id) {
            previous.cancel.cancel();
        }
        let Some(driver) = self.driver.as_ref() else {
            self.emit(Event::QueryFailed {
                id,
                error: DbError::NotConnected.to_string(),
            });
            return;
        };
        let cancel = CancellationToken::new();
        let options = QueryOptions {
            page_size: self.page_size,
            cancel: cancel.clone(),
        };
        let cursor = match &self.transaction {
            Some((_, transaction)) => transaction.execute(sql, options),
            None => driver.execute(sql, options),
        };
        let cursor = Arc::new(Mutex::new(cursor));
        tokio::spawn(fetch_page(id, Arc::clone(&cursor), self.events.clone(), internal));
        self.active.insert(id, ActiveQuery { cursor, cancel });
    }

    fn backup(&mut self, id: QueryId, path: PathBuf, tables: Vec<TableInfo>, internal: InternalSender) {
        let events = self.events.clone();
        let report = move |status| {
            let _ = events.send(Event::Backup { id, status });
        };
        let Some(driver) = self.driver.clone() else {
            return report(backup::Status::Failed(DbError::NotConnected.to_string()));
        };
        let cancel = CancellationToken::new();
        self.exports.insert(id, (cancel.clone(), false));
        tokio::spawn(async move {
            let progress = |progress| report(backup::Status::Running(progress));
            let result = backup::write(driver.as_ref(), path.clone(), tables, cancel, progress).await;
            report(match result {
                Ok(rows) => backup::Status::Finished { path, rows },
                Err(error) if error.is_cancelled() => backup::Status::Cancelled,
                Err(error) => backup::Status::Failed(error.to_string()),
            });
            let _ = internal.send(Internal::ExportDone { id });
        });
    }

    fn fill(&mut self, id: QueryId, plan: Arc<fake::Plan>, rows: u64, internal: InternalSender) {
        let events = self.events.clone();
        let report = move |status| {
            let _ = events.send(Event::Fill { id, status });
        };
        let Some(driver) = self.driver.clone() else {
            return report(fake::Status::Failed(DbError::NotConnected.to_string()));
        };
        let cancel = CancellationToken::new();
        self.imports.insert(id, cancel.clone());
        tokio::spawn(async move {
            let progress = |rows| report(fake::Status::Running(rows));
            let result = fake::run(driver.as_ref(), &plan, rows, &cancel, progress).await;
            let _ = internal.send(Internal::ImportDone { id });
            report(match result {
                Ok(rows) => fake::Status::Done(rows),
                Err(error) if error.is_cancelled() => fake::Status::Cancelled,
                Err(error) => fake::Status::Failed(error.to_string()),
            });
        });
    }

    fn copy(
        &mut self,
        id: QueryId,
        source: EngineHandle,
        plan: Arc<transfer::Plan>,
        internal: InternalSender,
    ) {
        let Some(driver) = self.driver.clone() else {
            return self.emit(copy_failed(id, DbError::NotConnected.to_string()));
        };
        let events = self.events.clone();
        let cancel = CancellationToken::new();
        self.imports.insert(id, cancel.clone());
        tokio::spawn(async move {
            let progress = |progress| {
                let status = transfer::Status::Running(progress);
                let _ = events.send(Event::Copy { id, status });
            };
            let outcome = transfer::run(driver.as_ref(), &source, &plan, &cancel, progress).await;
            let _ = internal.send(Internal::ImportDone { id });
            let status = transfer::Status::Done(Arc::new(outcome));
            let _ = events.send(Event::Copy { id, status });
        });
    }

    fn begin(&mut self, internal: InternalSender) {
        if self.transaction.is_some() {
            return;
        }
        let Some(driver) = self.driver.clone() else {
            return self.emit(Event::Transaction(Status::Failed(
                DbError::NotConnected.to_string(),
            )));
        };
        if !self.imports.is_empty() {
            return self.emit(Event::Transaction(Status::Failed(
                "Wait for the import or copy to finish first.".into(),
            )));
        }
        if driver.kind() == DriverKind::Sqlite {
            // An open result keeps a read lock, and the commit would wait for it.
            for (id, active) in self.active.drain() {
                active.cancel.cancel();
                let _ = self.events.send(Event::QueryCancelled { id });
            }
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let report = move |status| {
            let _ = internal.send(Internal::Transaction { generation, status });
        };
        self.transaction = Some((generation, Arc::new(Transaction::begin(driver, report))));
    }

    fn import(&mut self, id: QueryId, plan: ImportPlan, internal: InternalSender) {
        let Some(driver) = self.driver.clone() else {
            self.emit(Event::ImportFailed {
                id,
                error: DbError::NotConnected.to_string(),
            });
            return;
        };
        let cancel = CancellationToken::new();
        self.imports.insert(id, cancel.clone());
        let events = self.events.clone();
        let progress_events = self.events.clone();
        tokio::spawn(async move {
            let table = plan.table.clone();
            let progress = move |progress| {
                let _ = progress_events.send(Event::ImportProgress { id, progress });
            };
            let event = match import::import_file(driver, plan, cancel, progress).await {
                Ok(rows) => Event::ImportFinished { id, table, rows },
                Err(DbError::Cancelled) => Event::ImportCancelled { id },
                Err(error) => Event::ImportFailed {
                    id,
                    error: error.to_string(),
                },
            };
            let _ = internal.send(Internal::ImportDone { id });
            let _ = events.send(event);
        });
    }

    fn cancel_all(&mut self) {
        for (_, active) in self.active.drain() {
            active.cancel.cancel();
        }
        let exports = self.exports.drain().map(|(id, (cancel, _))| (id, cancel));
        for (_, cancel) in self.imports.drain().chain(exports) {
            cancel.cancel();
        }
    }

    fn emit(&self, event: Event) {
        // A closed channel means the front-end is shutting down.
        let _ = self.events.send(event);
    }
}

fn copy_failed(id: QueryId, error: String) -> Event {
    let status = transfer::Status::Done(Arc::new(transfer::Outcome {
        failed: vec![error],
        ..transfer::Outcome::default()
    }));
    Event::Copy { id, status }
}

async fn fetch_page(
    id: QueryId,
    cursor: SharedCursor,
    events: mpsc::UnboundedSender<Event>,
    internal: InternalSender,
) {
    let mut cursor = cursor.lock().await;
    let mut result = cursor.next_page().await;
    // The script goes on after a complete result, without waiting for the user.
    while let Ok(Some(page)) = &result {
        if page.done || !page.complete {
            break;
        }
        if let Ok(Some(page)) = result {
            let page = Arc::new(page);
            let _ = events.send(Event::Page { id, page });
        }
        result = cursor.next_page().await;
    }
    if cursor.is_finished() {
        let _ = internal.send(Internal::QueryFinished { id });
    }
    let event = match result {
        Ok(Some(page)) => Event::Page {
            id,
            page: Arc::new(page),
        },
        // Already exhausted (e.g. drained by an export): report an empty last page.
        Ok(None) => Event::Page {
            id,
            page: Arc::new(Page {
                columns: Arc::clone(cursor.columns()),
                complete: true,
                done: true,
                ..Page::default()
            }),
        },
        // The engine already reported the cancellation.
        Err(DbError::Cancelled) => return,
        Err(error) => Event::QueryFailed {
            id,
            error: error.to_string(),
        },
    };
    let _ = events.send(event);
}
