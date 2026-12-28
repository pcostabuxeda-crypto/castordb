//! Headless export. Use the same read-only connection and paged export as the UI.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use castordb_core::engine::{self, Event, Request};
use castordb_core::{ConnectionConfig, DriverKind, ExportFormat, DEFAULT_PAGE_SIZE};

use crate::app::{local_driver, Startup};

const USAGE: &str = "Usage: castordb export <database file or URL> (--query SQL | --file PATH) --output PATH [--force]\nFormats: .csv, .json, .jsonl, .ndjson, .xlsx, .parquet";

/// A release build uses the Windows GUI subsystem. A shell may already have
/// redirected stderr to a pipe or file. Leave that handle alone.
#[cfg(windows)]
fn attach_terminal() {
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, FILE_TYPE_PIPE};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
    };
    // SAFETY: These calls only inspect the process's standard handle and
    // attach this process to its parent console. No handle ownership changes.
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        if handle.is_null() || !matches!(GetFileType(handle), FILE_TYPE_DISK | FILE_TYPE_PIPE) {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    #[cfg(windows)]
    attach_terminal();
    let mut args = args.peekable();
    if args.peek().is_some_and(|arg| arg == "--help" || arg == "-h") {
        let _ = writeln!(io::stderr(), "{USAGE}");
        return ExitCode::SUCCESS;
    }
    match Export::parse(args).and_then(Export::run) {
        Ok(truncated) => {
            if truncated > 0 {
                let _ = writeln!(
                    io::stderr(),
                    "Warning: {truncated} cells exceeded Excel's length limit."
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(io::stderr(), "castordb export: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Export {
    database: ConnectionConfig,
    sql: String,
    format: ExportFormat,
    output: PathBuf,
    force: bool,
}

fn database(arg: &OsStr) -> Result<ConnectionConfig, String> {
    // Do not echo the original argument or URL parser diagnostics. Both can
    // include credentials, including tokens in the query string.
    let startup =
        Startup::parse(arg).map_err(|_| "Invalid database URL. Check its host, port and options.")?;
    Ok(match startup {
        Startup::Local(path) => {
            if path.to_string_lossy().contains("://") {
                return Err("Unsupported database URL scheme.".into());
            }
            if !path.is_file() {
                return Err("Read-only export needs an existing database file.".into());
            }
            if local_driver(&path) == Some(DriverKind::DuckDb) {
                ConnectionConfig::DuckDb { path }
            } else {
                ConnectionConfig::Sqlite { path }
            }
        }
        Startup::Postgres(c) => ConnectionConfig::Postgres(c),
        Startup::MySql(c) => ConnectionConfig::MySql(c),
        Startup::SqlServer(c) => ConnectionConfig::SqlServer(c),
        Startup::ClickHouse(c) => ConnectionConfig::ClickHouse(c),
        Startup::Oracle(c) => ConnectionConfig::Oracle(c),
        Startup::LibSql(c) => ConnectionConfig::LibSql(c),
    })
}

fn format(path: &Path) -> Option<ExportFormat> {
    let extension = path.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("ndjson") {
        return Some(ExportFormat::JsonLines);
    }
    ExportFormat::ALL
        .into_iter()
        .find(|f| f.extension().eq_ignore_ascii_case(extension))
}

impl Export {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self, String> {
        let source = args.next().ok_or(USAGE)?;
        let mut query = None;
        let mut file = None;
        let mut output = None;
        let mut force = false;
        while let Some(flag) = args.next() {
            let mut value = || {
                args.next()
                    .filter(|v| {
                        !v.is_empty()
                            && !matches!(v.to_str(), Some("--force" | "--output" | "--query" | "--file"))
                    })
                    .ok_or(USAGE)
            };
            match flag.to_str() {
                Some("--query") if query.is_none() && file.is_none() => {
                    query = Some(value()?.into_string().map_err(|_| "SQL must be UTF-8.")?);
                }
                Some("--file") if query.is_none() && file.is_none() => file = Some(PathBuf::from(value()?)),
                Some("--output") if output.is_none() => output = Some(PathBuf::from(value()?)),
                Some("--force") if !force => force = true,
                _ => return Err(USAGE.into()),
            }
        }
        let output = output.ok_or(USAGE)?;
        let format =
            format(&output).ok_or("Choose a .csv, .json, .jsonl, .ndjson, .xlsx or .parquet output file.")?;
        let sql = match (query, &file) {
            (Some(sql), _) => sql,
            (_, Some(path)) => std::fs::read_to_string(path)
                .map_err(|e| format!("Could not read the UTF-8 SQL file: {e}"))?,
            _ => return Err(USAGE.into()),
        };
        let sql = sql.trim_start_matches('\u{feff}').trim();
        if sql.is_empty() {
            return Err("The query is empty.".into());
        }
        let database = database(&source)?;
        if output.try_exists().map_err(|e| e.to_string())? {
            if !force {
                return Err("Output already exists. Use --force to replace it.".into());
            }
            let target = output.canonicalize().map_err(|e| e.to_string())?;
            if !output.is_file()
                || file.as_ref().and_then(|path| path.canonicalize().ok()).as_ref() == Some(&target)
                || matches!(&database, ConnectionConfig::Sqlite { path } | ConnectionConfig::DuckDb { path }
                    if path.canonicalize().ok().as_ref() == Some(&target))
            {
                return Err("Output must be a separate data file.".into());
            }
        }
        Ok(Self {
            database,
            sql: sql.to_owned(),
            format,
            output,
            force,
        })
    }

    fn run(self) -> Result<u64, String> {
        // Keep the core writer's .part file private, on the same filesystem
        // as the destination. Even two simultaneous exports cannot collide.
        let parent = self
            .output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let staging = tempfile::tempdir_in(parent).map_err(|e| format!("Cannot create output: {e}"))?;
        let path = staging
            .path()
            .join("result")
            .with_extension(self.format.extension());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("Cannot start the database runtime: {e}"))?;
        let truncated = runtime.block_on(write_result(self.database, self.sql, self.format, path.clone()))?;
        let result = tempfile::TempPath::try_from_path(path).map_err(|e| e.to_string())?;
        // The early existence check is only an optimization. Check again
        // atomically at publication in case another writer finished first.
        if self.force {
            result.persist(self.output)
        } else {
            result.persist_noclobber(self.output)
        }
        .map_err(|e| format!("Cannot publish output: {}", e.error))?;
        Ok(truncated)
    }
}

async fn write_result(
    database: ConnectionConfig,
    sql: String,
    format: ExportFormat,
    path: PathBuf,
) -> Result<u64, String> {
    let local = matches!(
        database,
        ConnectionConfig::Sqlite { .. } | ConnectionConfig::DuckDb { .. }
    );
    let (engine, mut events) = engine::spawn(DEFAULT_PAGE_SIZE);
    let send = |request| engine.send(request).map_err(|e| e.to_string());
    send(Request::ConnectReadOnly(database))?;
    let id = 1;
    let mut query = Some(sql);
    let mut destination = Some(path);
    while let Some(event) = events.recv().await {
        match event {
            Event::Connected { .. } => send(Request::Execute {
                id,
                sql: query.take().ok_or("Unexpected second connection.")?,
            })?,
            Event::Page { page, .. } => {
                if page.cut || (page.complete && !page.done) || page.columns.is_empty() {
                    return Err("Expected one complete result with columns.".into());
                }
                let page = Arc::unwrap_or_clone(page);
                send(Request::Export {
                    id,
                    rest: !page.done,
                    path: destination.take().ok_or("Expected one query result.")?,
                    output: format.into(),
                    columns: page.columns,
                    loaded: Arc::new(page.rows),
                })?;
            }
            Event::ExportProgress { .. } => {}
            Event::ExportFinished { cells_truncated, .. } => return Ok(cells_truncated),
            // Remote driver diagnostics may quote a URL, token or password.
            Event::ConnectFailed(_) => {
                return Err("Cannot open a read-only connection. Check the database and credentials.".into())
            }
            Event::QueryFailed { error, .. } if local => return Err(format!("Query failed: {error}")),
            Event::QueryFailed { .. } => {
                return Err("Query failed. Check the SQL and use a single read-only statement.".into())
            }
            Event::ExportFailed { error, .. } if local => return Err(format!("Export failed: {error}")),
            Event::ExportFailed { .. } => {
                return Err("Export failed while reading rows or writing the output file.".into())
            }
            _ => return Err("The export was interrupted.".into()),
        }
    }
    Err("The database engine stopped unexpectedly.".into())
}
