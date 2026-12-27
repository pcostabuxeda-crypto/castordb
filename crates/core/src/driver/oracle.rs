//! Oracle Database driver (12.2 and later).
//!
//! `oracledb` is Oracle's own driver, in Rust and without its client libraries.
//! Its calls block, so each runs on a blocking thread, through a [`relay`] that
//! can interrupt it. Tables carry their owner as schema.
//!
//! Oracle opens a transaction by itself and DDL commits it: a script commits
//! when it ends, and an error or a cancellation drops the connection, which
//! rolls back what was not committed. Protected pools check the statement, run
//! it in a `READ ONLY` transaction and, from Oracle 23ai, in a session that
//! rejects every write. Before that, a function called by a query can still
//! write through a transaction of its own.

mod catalog;
mod relay;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use oracledb::{Connection, ErrorKind, JsonValue, Metadata, ToDbValue};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_util::sync::CancellationToken;

use super::{tls, DatabaseDriver};
use crate::activity::Running;
use crate::config::{DriverKind, OracleConfig, SslMode};
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::plan::PlanRow;
use crate::query::{self, PageSender, QueryCursor, QueryOptions};
use crate::structure::Structure;
use crate::transaction::{State, SAVEPOINT};
use crate::types::{ColumnInfo, ColumnMeta, Page, Row, TableInfo, TableRef, Value};
use relay::{Interrupt, Relay, Tls};

/// One per open query tab plus headroom for introspection.
const MAX_CONNECTIONS: usize = 8;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle connections older than this are replaced: firewalls drop quiet TCP sessions.
const MAX_IDLE: Duration = Duration::from_secs(600);
/// How long the server may take to answer an interrupt.
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a cancelled run of a transaction has to notice it between two rows.
const GRACE: Duration = Duration::from_millis(200);
/// Rows per round trip, whatever the page size.
const MAX_FETCH: usize = 1000;

/// The formats of [`decode`], so that a value copied from the grid works in SQL
/// and in edits. The driver shows time zones as UTC, so that is the session's.
pub(crate) const SESSION: &str = "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS' \
    NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF' \
    NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM' \
    NLS_NUMERIC_CHARACTERS = '.,' TIME_ZONE = '+00:00'";

/// Driver for Oracle Database.
pub struct OracleDriver {
    pool: Arc<Pool>,
    label: String,
    read_only: bool,
}

impl OracleDriver {
    pub async fn connect(config: &OracleConfig) -> Result<Self, DbError> {
        Self::connect_with_access(config, false, None).await
    }

    pub(super) async fn connect_with_access(
        config: &OracleConfig,
        read_only: bool,
        tunnel: Option<u16>,
    ) -> Result<Self, DbError> {
        if config.database.trim().is_empty() {
            return Err(DbError::InvalidConfig(
                "Enter the service name, such as FREEPDB1 or ORCLPDB1.".into(),
            ));
        }
        let address = match tunnel {
            Some(port) => ("127.0.0.1".into(), port),
            None => (config.host.clone(), config.port),
        };
        let tls = tokio::time::timeout(CONNECT_TIMEOUT, choose_tls(config, &address))
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??;
        let pool = Pool {
            config: config.clone(),
            address,
            tls,
            read_only,
            idle: Mutex::new(Vec::new()),
            permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        };
        // Report a wrong password or service now, not on first use.
        let probe = pool.get().await?;
        pool.put(probe);
        Ok(Self {
            pool: Arc::new(pool),
            label: config.label(),
            read_only,
        })
    }
}

/// Decides once whether this server gets TLS.
async fn choose_tls(config: &OracleConfig, address: &(String, u16)) -> Result<Option<Tls>, DbError> {
    if config.ssl_mode == SslMode::Disable {
        return Ok(None);
    }
    let tls = Tls {
        connector: tls::connector(config.ssl_mode, config.ca_file.as_deref()).await?,
        name: ServerName::try_from(config.host.clone())
            .map_err(|_| DbError::InvalidConfig("The host name is not valid.".into()))?,
    };
    if config.ssl_mode == SslMode::Prefer {
        // A port without TLS hangs up at once when it gets the greeting.
        let socket = TcpStream::connect((address.0.as_str(), address.1)).await?;
        if tls.start(socket).await.is_err() {
            return Ok(None);
        }
    }
    Ok(Some(tls))
}

/// A handful of logged-in sessions. One goes back only after a clean finish; on
/// any error or cancellation it is dropped, which closes the socket.
struct Pool {
    config: OracleConfig,
    /// Not the host of `config` when an SSH tunnel leads to it.
    address: (String, u16),
    tls: Option<Tls>,
    read_only: bool,
    idle: Mutex<Vec<(Session, Instant)>>,
    permits: Arc<Semaphore>,
}

struct Session {
    relay: Relay,
    /// Only empty while the session is dropped.
    conn: Option<Connection>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Closing waits for the relay, which needs the runtime's threads. The
        // runtime may even be shutting down, so this is a thread of its own.
        let conn = self.conn.take();
        let _ = std::thread::Builder::new().spawn(move || drop(conn));
    }
}

struct Pooled {
    session: Session,
    _permit: OwnedSemaphorePermit,
}

impl Pool {
    async fn get(&self) -> Result<Pooled, DbError> {
        let permit = tokio::time::timeout(ACQUIRE_TIMEOUT, Arc::clone(&self.permits).acquire_owned())
            .await
            .map_err(|_| DbError::Internal("all Oracle connections are busy".into()))?
            .map_err(|_| DbError::NotConnected)?;
        let reusable = self.idle.lock().ok().and_then(|mut idle| {
            idle.retain(|(_, since)| since.elapsed() < MAX_IDLE);
            idle.pop().map(|(session, _)| session)
        });
        let session = match reusable {
            Some(session) => session,
            None => tokio::time::timeout(CONNECT_TIMEOUT, self.open())
                .await
                .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??,
        };
        Ok(Pooled {
            session,
            _permit: permit,
        })
    }

    fn put(&self, conn: Pooled) {
        if let Ok(mut idle) = self.idle.lock() {
            idle.push((conn.session, Instant::now()));
        }
    }

    async fn open(&self) -> Result<Session, DbError> {
        let config = &self.config;
        let mut relay = Relay::open(&self.address.0, self.address.1, self.tls.as_ref()).await?;
        let options = oracledb::Config::default()
            .set_credentials(&config.user, config.password.as_deref().unwrap_or_default())
            .set_program("CastorDB")?
            .set_connect_string(&format!("127.0.0.1:{}/{}", relay.port, config.database.trim()))?;
        let read_only = self.read_only;
        let conn = blocking(move || {
            let conn = oracledb::connect(options)?;
            conn.execute(SESSION, &[])?;
            if read_only {
                // Oracle 23ai enforces it; before that, see `run_protected`.
                let _ = conn.execute("ALTER SESSION SET READ_ONLY = TRUE", &[]);
            }
            Ok(conn)
        })
        .await;
        match conn {
            Ok(conn) => Ok(Session {
                relay,
                conn: Some(conn),
            }),
            Err(error) => Err(match (&error, relay.failure().await) {
                (DbError::Oracle(text), Some(cause)) if text == CLOSED => cause,
                _ => error,
            }),
        }
    }

    /// Runs `work` on a session that returns to the pool if all goes well.
    async fn run<T: Send + 'static>(
        &self,
        cancel: &CancellationToken,
        work: impl FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    ) -> Result<T, DbError> {
        let conn = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DbError::Cancelled),
            conn = self.get() => conn?,
        };
        let interrupt = conn.session.relay.interrupt();
        let watch = tokio::spawn(stop_on_cancel(interrupt, cancel.clone()));
        let result = blocking(move || {
            let value = work(conn.session.conn.as_ref().ok_or(DbError::NotConnected)?)?;
            Ok((value, conn))
        })
        .await;
        watch.abort();
        if cancel.is_cancelled() {
            // An interrupt may still be on its way: never reuse this session.
            return Err(DbError::Cancelled);
        }
        let (value, conn) = result?;
        self.put(conn);
        Ok(value)
    }

    /// For short reads that nobody cancels.
    async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    ) -> Result<T, DbError> {
        self.run(&CancellationToken::new(), work).await
    }
}

async fn stop_on_cancel(interrupt: Interrupt, cancel: CancellationToken) {
    cancel.cancelled().await;
    interrupt.send();
    tokio::time::sleep(INTERRUPT_TIMEOUT).await;
    interrupt.disconnect();
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, DbError> + Send + 'static,
) -> Result<T, DbError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| DbError::Internal(format!("Oracle task failed: {error}")))?
}

const CLOSED: &str = "The server closed the connection.";

impl From<oracledb::Error> for DbError {
    fn from(error: oracledb::Error) -> Self {
        // The library names the local relay in some of these, not the server.
        Self::Oracle(match error.kind() {
            ErrorKind::DeadConnection => CLOSED.into(),
            ErrorKind::InvalidServiceName(_, service, ..) => {
                format!("The server has no service named \"{service}\".")
            }
            ErrorKind::ListenerRefusedConnection(.., code) => {
                format!("The server refused the connection (ORA-{code}).")
            }
            ErrorKind::UnsupportedDbType(kind) => format!(
                "Columns of type {} cannot be shown. Convert them in the query, or leave them out.",
                kind.name().trim_start_matches("DB_TYPE_")
            ),
            // Then comes a link to the manual.
            _ => match error.to_string().split_once("\nHelp: ") {
                Some((message, _)) => message.to_owned(),
                None => error.to_string(),
            },
        })
    }
}

#[async_trait]
impl DatabaseDriver for OracleDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Oracle
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn running_queries(&self) -> Result<Vec<Running>, DbError> {
        self.pool.read(catalog::running).await
    }

    /// Needs Oracle 18c. The session goes on; only its call fails.
    async fn stop_query(&self, id: &str) -> Result<(), DbError> {
        let session = id
            .split_once(',')
            .and_then(|(sid, serial)| Some((sid.parse::<u32>().ok()?, serial.parse::<u32>().ok()?)));
        let (sid, serial) = session.ok_or(DbError::Finished)?;
        let sql = format!("ALTER SYSTEM CANCEL SQL '{sid}, {serial}'");
        self.pool
            .read(move |conn| Ok(conn.execute(&sql, &[]).map(drop)?))
            .await
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        self.pool.read(catalog::tables).await
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let table = table.clone();
        self.pool.read(move |conn| catalog::columns(conn, &table)).await
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        let rows = self
            .pool
            .read(move |conn| {
                conn.execute(&command, &[])?;
                let rows = plan(conn);
                // The plan was only written to a temporary table.
                conn.rollback()?;
                rows
            })
            .await?;
        Ok(crate::plan::oracle(rows))
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        self.pool.read(catalog::schema).await
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let table = table.clone();
        self.pool.read(move |conn| catalog::structure(conn, &table)).await
    }

    async fn begin(&self) -> Result<Box<dyn crate::transaction::Session>, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        // Every session here is in a transaction: the driver has no autocommit.
        Ok(Box::new(Open {
            conn: Some(self.pool.get().await?),
            state: State::Open,
        }))
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let statements = plan.statements().to_vec();
        self.pool
            .read(move |conn| {
                // A script may have changed how this session reads dates.
                conn.execute(SESSION, &[])?;
                for statement in &statements {
                    // Only EditPlan can construct these quoted, single-statement queries.
                    // On failure the dropped connection rolls the transaction back.
                    crate::edits::check_count(conn.execute(statement, &[])?.rows_affected())?;
                }
                Ok(conn.commit()?)
            })
            .await
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let pool = Arc::clone(&self.pool);
        let read_only = self.read_only;
        tokio::spawn(async move {
            let pages = Pages {
                tx: tx.clone(),
                cancel: options.cancel.clone(),
                size: options.page_size.max(1),
                handle: Handle::current(),
            };
            let result = pool
                .run(&options.cancel, move |conn| {
                    if read_only {
                        run_protected(conn, &sql, &pages)
                    } else {
                        run_script(conn, &sql, &pages, true).map(|_| ())
                    }
                })
                .await;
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
        let created = Arc::new(AtomicBool::new(false));
        let result = {
            let (created, cancel) = (Arc::clone(&created), cancel.clone());
            let (table, columns, handle) = (table.clone(), columns.to_vec(), Handle::current());
            self.pool
                .run(&cancel.clone(), move |conn| {
                    conn.execute(SESSION, &[])?;
                    if let Some(setup) = setup {
                        // Names in `setup` are quoted with `DriverKind::quote`.
                        conn.execute(&setup, &[])?;
                        created.store(true, Ordering::Relaxed);
                    }
                    let written = insert_all(conn, &table, &columns, || {
                        handle.block_on(import::recv_batch(&mut rows, &cancel))
                    })?;
                    conn.commit()?;
                    Ok(written)
                })
                .await
        };
        let Err(error) = result else { return result };
        if created.load(Ordering::Relaxed) {
            // CREATE TABLE was committed by itself, so undo it by hand.
            let name = table.sql_name_for(DriverKind::Oracle);
            let drop = format!("DROP TABLE {name} PURGE");
            let dropped = self.pool.read(move |conn| Ok(conn.execute(&drop, &[])?)).await;
            if let Err(problem) = dropped {
                return Err(DbError::Import(format!(
                    "{error}. The new table {name} is still there, empty: {problem}"
                )));
            }
        }
        Err(error)
    }

    async fn close(&self) {
        self.pool.permits.close();
        let idle = match self.pool.idle.lock() {
            Ok(mut idle) => std::mem::take(&mut *idle),
            Err(_) => Vec::new(),
        };
        let _ = blocking(move || {
            for (mut session, _) in idle {
                let _ = session.conn.take().map(|mut conn| conn.close());
            }
            Ok(())
        })
        .await;
    }
}

fn plan(conn: &Connection) -> Result<Vec<PlanRow>, DbError> {
    let rows = conn.query(
        "SELECT id, parent_id, operation || NVL2(options, ' ' || options, ''), \
                NVL2(object_name, object_owner || '.' || object_name, NULL), \
                access_predicates, filter_predicates, cardinality, cost \
         FROM plan_table WHERE statement_id = 'CASTORDB' ORDER BY id",
        &[],
    )?;
    rows.map(|row| {
        let row = row?;
        let text = |index: usize| row.get::<Option<String>>(index);
        let number = |index: usize| -> Result<Option<f64>, DbError> {
            Ok(text(index)?.and_then(|number| number.parse().ok()))
        };
        let details = [text(3)?, text(4)?, text(5)?];
        Ok(PlanRow {
            id: number(0)?.unwrap_or_default() as i64,
            parent: number(1)?.map(|id| id as i64),
            operation: text(2)?.unwrap_or_default(),
            detail: details.into_iter().flatten().collect::<Vec<_>>().join(" · "),
            rows: number(6)?.map(|rows| rows as u64),
            cost: number(7)?,
        })
    })
    .collect()
}

/// Where the rows of a query go.
struct Pages {
    tx: PageSender,
    cancel: CancellationToken,
    size: usize,
    handle: Handle,
}

impl Pages {
    fn send(&self, page: Page) -> Result<(), DbError> {
        self.handle
            .block_on(query::send_page(&self.tx, &self.cancel, page))
    }

    /// Sends the full pages of a result and returns what is left for the last one.
    /// With `release`, commits before the first of them: the rest waits until the
    /// user scrolls, which must not hold locks. Errors in the first page still
    /// undo the script.
    fn stream(
        &self,
        conn: &Connection,
        sql: &str,
        mut release: bool,
    ) -> Result<(Arc<[ColumnMeta]>, Vec<Row>), DbError> {
        let fetch = self.size.min(MAX_FETCH) as u32;
        let statement = conn.statement(sql)?.fetch_array_size(fetch).prefetch_rows(fetch);
        let cursor = statement.build()?.query(&[])?;
        let columns: Arc<[ColumnMeta]> = cursor
            .columns()
            .iter()
            .map(|column| ColumnMeta {
                name: column.name().to_owned(),
                type_name: column.data_type(),
            })
            .collect();
        let mut rows = Vec::new();
        for row in cursor {
            if self.cancel.is_cancelled() {
                return Err(DbError::Cancelled);
            }
            let row = row?;
            rows.push(
                row.columns()
                    .iter()
                    .enumerate()
                    .map(|(index, column)| decode(&row, index, column))
                    .collect::<Result<Row, _>>()?,
            );
            if rows.len() == self.size {
                if std::mem::take(&mut release) {
                    conn.commit()?;
                }
                self.send(Page {
                    columns: Arc::clone(&columns),
                    rows: std::mem::take(&mut rows),
                    done: false,
                    rows_affected: None,
                })?;
            }
        }
        Ok((columns, rows))
    }
}

fn run_protected(conn: &Connection, sql: &str, pages: &Pages) -> Result<(), DbError> {
    let statement = crate::sql::read_only_statement(DriverKind::Oracle, sql)?;
    conn.execute("SET TRANSACTION READ ONLY", &[])?;
    let (columns, rows) = pages.stream(conn, statement, false)?;
    conn.rollback()?;
    pages.send(Page {
        columns,
        rows,
        done: true,
        rows_affected: Some(0),
    })
}

/// The session of an open transaction.
struct Open {
    /// Empty if a run took it and never returned.
    conn: Option<Pooled>,
    state: State,
}

/// `None` until the transaction changes something.
fn transaction_id(conn: &Connection) -> Result<Option<String>, DbError> {
    let rows = catalog::rows(
        conn,
        "SELECT DBMS_TRANSACTION.LOCAL_TRANSACTION_ID FROM DUAL",
        &[],
    )?;
    Ok(rows.into_iter().flatten().flatten().next())
}

#[async_trait]
impl crate::transaction::Session for Open {
    async fn run(
        &mut self,
        sql: &str,
        page_size: usize,
        pages: &PageSender,
        cancel: &CancellationToken,
    ) -> Result<(), DbError> {
        let conn = self.conn.take().ok_or(DbError::NotConnected)?;
        let sent = Arc::new(AtomicBool::new(false));
        let watch = {
            let interrupt = conn.session.relay.interrupt();
            let (cancel, sent) = (cancel.clone(), Arc::clone(&sent));
            tokio::spawn(async move {
                cancel.cancelled().await;
                // Rows stop without it.
                tokio::time::sleep(GRACE).await;
                sent.store(true, Ordering::Relaxed);
                stop_on_cancel(interrupt, cancel).await;
            })
        };
        let pages = Pages {
            tx: pages.clone(),
            cancel: cancel.clone(),
            size: page_size.max(1),
            handle: Handle::current(),
        };
        let sql = sql.to_owned();
        let (conn, result) = blocking(move || {
            let result = conn
                .session
                .conn
                .as_ref()
                .ok_or(DbError::NotConnected)
                .and_then(|conn| {
                    let before = transaction_id(conn)?;
                    conn.execute(&format!("SAVEPOINT {SAVEPOINT}"), &[])?;
                    let done = run_script(conn, &sql, &pages, false)?;
                    let after = transaction_id(conn)?;
                    // PL/SQL can commit too, and then it is another transaction.
                    let committed = match before {
                        Some(_) => after != before,
                        None => after.is_none() && done.affected > 0,
                    };
                    Ok(done.ddl || committed)
                });
            Ok((conn, result))
        })
        .await?;
        watch.abort();
        // An interrupt that stopped nothing may still be on its way.
        let interrupted = matches!(&result, Err(DbError::Oracle(error)) if error.contains("ORA-01013"));
        self.state = match &result {
            _ if sent.load(Ordering::Relaxed) && !interrupted => State::Over,
            Ok(true) => State::Restarted,
            _ => State::Open,
        };
        self.conn = Some(conn);
        if cancel.is_cancelled() {
            return Err(DbError::Cancelled);
        }
        result.map(|_| ())
    }

    async fn settle(&mut self, keep: bool) -> State {
        if keep || self.state == State::Over {
            return self.state;
        }
        let Some(conn) = self.conn.take() else {
            return State::Over;
        };
        let undone = blocking(move || {
            let session = conn.session.conn.as_ref().ok_or(DbError::NotConnected)?;
            let result = session.execute(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"), &[]);
            Ok((result.map(|_| ()).map_err(DbError::from), conn))
        });
        match undone.await {
            Ok((result, conn)) => {
                self.conn = Some(conn);
                match result {
                    Ok(()) => State::Open,
                    // It went with the transaction it was in.
                    Err(DbError::Oracle(error)) if error.contains("ORA-01086") => State::Restarted,
                    Err(_) => State::Over,
                }
            }
            Err(_) => State::Over,
        }
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        let conn = self.conn.take().ok_or(DbError::NotConnected)?;
        blocking(move || {
            let session = conn.session.conn.as_ref().ok_or(DbError::NotConnected)?;
            let ended = if commit {
                session.commit()
            } else {
                session.rollback()
            };
            Ok(ended?)
        })
        .await
    }
}

/// What a script did.
struct Done {
    /// It has DDL, which commits by itself.
    ddl: bool,
    affected: u64,
}

/// Runs the statements of a script in order and shows its first result.
/// Without `commit`, leaves the transaction open.
fn run_script(conn: &Connection, sql: &str, pages: &Pages, commit: bool) -> Result<Done, DbError> {
    let statements = crate::params::statements(DriverKind::Oracle, sql);
    let mut shown = None;
    let mut affected = 0u64;
    let mut ddl = false;
    // Such as "the password will expire", which says nothing of this script.
    let warning = conn.last_warning()?;
    for (index, range) in statements.iter().enumerate() {
        if pages.cancel.is_cancelled() {
            return Err(DbError::Cancelled);
        }
        let mut text = &sql[range.clone()];
        if text
            .get(..4)
            .is_some_and(|word| word.eq_ignore_ascii_case("WITH"))
        {
            // `WITH FUNCTION` keeps its last `;`, which belongs to the script.
            text = text.trim_end_matches(|c: char| c == ';' || c.is_whitespace());
        }
        let mut statement = conn.statement(text)?.build()?;
        if statement.is_query() {
            drop(statement);
            if shown.is_some() {
                conn.query(text, &[])?;
                continue;
            }
            // The rows of `FOR UPDATE` cannot be read after a commit.
            let release = commit
                && index > 0
                && index + 1 == statements.len()
                && !text.to_uppercase().contains("UPDATE");
            shown = Some(pages.stream(conn, text, release)?);
            continue;
        }
        let dml = statement.is_dml();
        ddl |= statement.is_ddl();
        let result = statement.execute(&[])?;
        if dml {
            affected = affected.saturating_add(result.rows_affected());
        }
        if conn.last_warning()? != warning {
            return Err(compile_error(conn));
        }
    }
    if commit {
        conn.commit()?;
    }
    let (columns, rows) = shown.unwrap_or_else(|| (Arc::from(Vec::new()), Vec::new()));
    pages.send(Page {
        columns,
        rows,
        done: true,
        rows_affected: Some(affected),
    })?;
    Ok(Done { ddl, affected })
}

/// Oracle keeps PL/SQL that does not compile and only warns about it.
fn compile_error(conn: &Connection) -> DbError {
    let errors = catalog::rows(
        conn,
        "SELECT 'Line ' || line || ': ' || text FROM user_errors \
         WHERE attribute = 'ERROR' AND (name, type) IN ( \
           SELECT object_name, object_type FROM user_objects WHERE status = 'INVALID' \
           ORDER BY last_ddl_time DESC FETCH FIRST 1 ROW ONLY) \
         ORDER BY sequence",
        &[],
    )
    .unwrap_or_default();
    let errors: Vec<_> = errors.into_iter().flatten().flatten().collect();
    DbError::Oracle(format!("Saved, but it does not compile.\n{}", errors.join("\n")))
}

/// Integers, floats and booleans keep their types; other numbers stay text to
/// keep their exact digits. Dates and intervals use the formats of [`SESSION`].
fn decode(row: &oracledb::Row, index: usize, column: &Metadata) -> Result<Value, DbError> {
    use oracledb as db;
    let kind = column.db_type();
    let is = |kinds: &[&db::DbType]| kinds.contains(&kind);
    macro_rules! read {
        ($type:ty, $value:expr) => {
            row.get::<Option<$type>>(index)?.map_or(Value::Null, $value)
        };
    }
    Ok(if is(&[db::DB_TYPE_NUMBER]) {
        read!(String, |digits| match digits.parse() {
            Ok(integer) => Value::Int(integer),
            Err(_) => Value::Text(digits),
        })
    } else if is(&[db::DB_TYPE_BINARY_DOUBLE]) {
        read!(f64, Value::Float)
    } else if is(&[db::DB_TYPE_BINARY_FLOAT]) {
        read!(f32, |v| Value::Float(v.into()))
    } else if is(&[db::DB_TYPE_BOOLEAN]) {
        read!(bool, Value::Bool)
    } else if is(&[db::DB_TYPE_RAW, db::DB_TYPE_LONG_RAW, db::DB_TYPE_BLOB]) {
        read!(Vec<u8>, Value::Bytes)
    } else if is(&[db::DB_TYPE_DATE, db::DB_TYPE_TIMESTAMP]) {
        read!(db::OracleTimestamp, |v| Value::Text(moment(&v)))
    } else if is(&[db::DB_TYPE_TIMESTAMP_TZ, db::DB_TYPE_TIMESTAMP_LTZ]) {
        read!(db::OracleTimestamp, |v| Value::Text(moment(&v) + " +00:00"))
    } else if is(&[db::DB_TYPE_INTERVAL_DS]) {
        read!(db::OracleIntervalDS, |v| {
            let negative = v.days() < 0 || v.hours() < 0 || v.minutes() < 0 || v.seconds() < 0;
            Value::Text(format!(
                "{}{} {:02}:{:02}:{:02}{}",
                if negative || v.nanoseconds() < 0 { "-" } else { "" },
                v.days().unsigned_abs(),
                v.hours().unsigned_abs(),
                v.minutes().unsigned_abs(),
                v.seconds().unsigned_abs(),
                fraction(v.nanoseconds().unsigned_abs())
            ))
        })
    } else if is(&[db::DB_TYPE_INTERVAL_YM]) {
        read!(db::OracleIntervalYM, |v| {
            let sign = if v.years() < 0 || v.months() < 0 { "-" } else { "" };
            Value::Text(format!(
                "{sign}{}-{}",
                v.years().unsigned_abs(),
                v.months().unsigned_abs()
            ))
        })
    } else if is(&[db::DB_TYPE_JSON]) {
        read!(JsonValue, |v| Value::Text(json(&v)))
    } else if is(&[db::DB_TYPE_VECTOR]) {
        read!(db::Vector, |v| Value::Text(vector(&v)))
    } else if is(&[db::DB_TYPE_OBJECT]) {
        read!(db::DbObject, |_| Value::Text(format!("({})", column.data_type())))
    } else {
        read!(String, Value::Text)
    })
}

/// The part of a second after the point, without the zeros at its end.
fn fraction(nanoseconds: u32) -> String {
    match nanoseconds {
        0 => String::new(),
        nanos => format!(".{nanos:09}").trim_end_matches('0').to_owned(),
    }
}

fn moment(v: &oracledb::OracleTimestamp) -> String {
    format!(
        "{}{:04}-{:02}-{:02} {:02}:{:02}:{:02}{}",
        if v.year() < 0 { "-" } else { "" },
        v.year().unsigned_abs(),
        v.month(),
        v.day(),
        v.hour(),
        v.minute(),
        v.second(),
        fraction(v.nanoseconds())
    )
}

/// Keys arrive in no particular order, so they are sorted.
fn json(value: &JsonValue) -> String {
    let quoted = |text: &str| serde_json::Value::from(text).to_string();
    match value {
        JsonValue::Null => "null".into(),
        JsonValue::Boolean(v) => v.to_string(),
        JsonValue::Number(v) => v.to_string(),
        JsonValue::BinaryDouble(v) => serde_json::Value::from(*v).to_string(),
        JsonValue::BinaryFloat(v) => serde_json::Value::from(*v).to_string(),
        JsonValue::String(v) => quoted(v),
        JsonValue::Timestamp(v) => quoted(&moment(v)),
        JsonValue::IntervalDS(v) => quoted(&v.to_string()),
        JsonValue::IntervalYM(v) => quoted(&v.to_string()),
        JsonValue::Raw(v) | JsonValue::JsonId(v) => {
            quoted(&v.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
        }
        JsonValue::Vector(v) => vector(v),
        JsonValue::JsonArray(items) => {
            format!("[{}]", items.iter().map(json).collect::<Vec<_>>().join(","))
        }
        JsonValue::JsonObject(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by_key(|(name, _)| *name);
            let fields: Vec<_> = fields
                .into_iter()
                .map(|(name, value)| format!("{}:{}", quoted(name), json(value)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
    }
}

/// Oracle's own text form of a vector.
fn vector(value: &oracledb::Vector) -> String {
    use oracledb::{Vector, VectorData};
    fn list<T: ToString>(values: &[T]) -> String {
        let values: Vec<_> = values.iter().map(T::to_string).collect();
        format!("[{}]", values.join(","))
    }
    let data = |data: &VectorData| match data {
        VectorData::Binary(v) => list(v),
        VectorData::Float32(v) => list(v),
        VectorData::Float64(v) => list(v),
        VectorData::Int8(v) => list(v),
    };
    match value {
        Vector::Dense(values) => data(values),
        Vector::Sparse(v) => format!(
            "[{},{},{}]",
            v.num_dimensions(),
            list(v.indices()),
            data(v.values())
        ),
    }
}

/// One `INSERT` per batch, inside the transaction. Oracle converts the text.
fn insert_all(
    conn: &Connection,
    table: &TableRef,
    columns: &[String],
    mut next: impl FnMut() -> Result<Next, DbError>,
) -> Result<u64, DbError> {
    let kind = DriverKind::Oracle;
    let names: Vec<String> = columns.iter().map(|name| kind.quote(name)).collect();
    let binds: Vec<String> = (1..=columns.len()).map(|i| format!(":{i}")).collect();
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        table.sql_name_for(kind),
        names.join(", "),
        binds.join(", ")
    );
    let declared = catalog::columns(conn, table)?;
    let moments: Vec<Option<Moment>> = columns
        .iter()
        .map(|name| Moment::of(&declared.iter().find(|column| column.name == *name)?.data_type))
        .collect();
    let mut written = 0;
    loop {
        let Next::Rows(batch) = next()? else {
            return Ok(written);
        };
        // Every row must send the same type to a column, also for NULL.
        let binary: Vec<bool> = (0..columns.len())
            .map(|at| {
                batch
                    .iter()
                    .any(|row| matches!(row.get(at), Some(Value::Bytes(_))))
            })
            .collect();
        let batch: Vec<Vec<Box<dyn ToDbValue>>> = batch
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .zip(moments.iter().zip(&binary))
                    .map(|(value, (moment, binary))| bind(value, *moment, *binary))
                    .collect()
            })
            .collect();
        let cells: Vec<Vec<&dyn ToDbValue>> = batch
            .iter()
            .map(|row| row.iter().map(|cell| cell.as_ref()).collect())
            .collect();
        let rows: Vec<&[&dyn ToDbValue]> = cells.iter().map(Vec::as_slice).collect();
        conn.execute_batch(&sql, rows.as_slice())?;
        written += batch.len() as u64;
    }
}

fn bind(value: Value, moment: Option<Moment>, binary: bool) -> Box<dyn ToDbValue> {
    let text = match value {
        Value::Null if binary => return Box::new(None::<Vec<u8>>),
        Value::Bytes(bytes) => return Box::new(Some(bytes)),
        Value::Null => None,
        Value::Bool(value) => Some(u8::from(value).to_string()),
        Value::Text(text) => Some(match moment {
            Some(moment) => moment.write(&text),
            None => text,
        }),
        Value::Int(value) => Some(value.to_string()),
        Value::Float(value) => Some(value.to_string()),
    };
    Box::new(text)
}

/// What a date column can hold.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Moment {
    Date,
    Timestamp,
    Zoned,
}

impl Moment {
    fn of(data_type: &str) -> Option<Self> {
        if data_type == "DATE" {
            Some(Self::Date)
        } else if !data_type.starts_with("TIMESTAMP") {
            None
        } else if data_type.ends_with(") WITH TIME ZONE") {
            Some(Self::Zoned)
        } else {
            Some(Self::Timestamp)
        }
    }

    /// ISO 8601 in the formats of [`SESSION`], without the parts the column
    /// cannot hold. Oracle reports text that is not a date.
    fn write(self, text: &str) -> String {
        let Some((date, time)) = text
            .split_at_checked(10)
            .and_then(|(date, rest)| Some((date, rest.strip_prefix(['T', ' '])?)))
        else {
            return text.to_owned();
        };
        let (clock, zone) = time.split_at(time.find(['Z', '+', '-']).unwrap_or(time.len()));
        let clock = clock.trim_end();
        match self {
            Self::Date => format!("{date} {}", clock.split('.').next().unwrap_or(clock)),
            Self::Timestamp => format!("{date} {clock}"),
            Self::Zoned if zone.is_empty() => format!("{date} {clock}"),
            Self::Zoned if zone == "Z" => format!("{date} {clock} +00:00"),
            Self::Zoned => format!("{date} {clock} {zone}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates_fit_the_column() {
        let iso = "2026-01-02T03:04:05.678+02:00";
        assert_eq!(Moment::Date.write(iso), "2026-01-02 03:04:05");
        assert_eq!(Moment::Timestamp.write(iso), "2026-01-02 03:04:05.678");
        assert_eq!(Moment::Zoned.write(iso), "2026-01-02 03:04:05.678 +02:00");
        assert_eq!(
            Moment::Zoned.write("2026-01-02 03:04:05Z"),
            "2026-01-02 03:04:05 +00:00"
        );
        for text in ["2026-01-02", "", "never", "ñññññññññ"] {
            assert_eq!(Moment::Date.write(text), text);
        }
        for (name, kind) in [
            ("DATE", Some(Moment::Date)),
            ("TIMESTAMP(6)", Some(Moment::Timestamp)),
            ("TIMESTAMP(6) WITH TIME ZONE", Some(Moment::Zoned)),
            ("TIMESTAMP(6) WITH LOCAL TIME ZONE", Some(Moment::Timestamp)),
            ("VARCHAR2(20)", None),
        ] {
            assert_eq!(Moment::of(name), kind, "{name}");
        }
    }

    #[test]
    fn documents_keep_their_digits_and_sort_their_keys() {
        let value = JsonValue::JsonObject(
            [
                ("b".into(), JsonValue::String("é\"".into())),
                ("a".into(), JsonValue::JsonArray(vec![JsonValue::Null])),
            ]
            .into(),
        );
        assert_eq!(json(&value), r#"{"a":[null],"b":"é\""}"#);
    }
}
