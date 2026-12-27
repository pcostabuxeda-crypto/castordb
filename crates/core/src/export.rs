//! CSV, JSON, JSON Lines, Excel, Parquet and SQL `INSERT` export that streams
//! rows to disk in bounded batches instead of collecting them in RAM.

mod parquet;
mod xlsx;

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::error::DbError;
use crate::insert::{self, InsertInto};
use crate::query::QueryCursor;
use crate::types::{ColumnMeta, Row, Value};

/// File format of an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    #[default]
    Csv,
    /// One JSON array of objects, one object per row.
    Json,
    /// One JSON object per line (`.jsonl`).
    JsonLines,
    /// An Excel workbook, split into more worksheets past Excel's row limit.
    Xlsx,
    /// Apache Parquet with one typed column per result column.
    Parquet,
}

impl ExportFormat {
    pub const ALL: [Self; 5] = [Self::Csv, Self::Json, Self::JsonLines, Self::Xlsx, Self::Parquet];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::JsonLines => "jsonl",
            Self::Xlsx => "xlsx",
            Self::Parquet => "parquet",
        }
    }
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::JsonLines => "JSON Lines",
            Self::Xlsx => "Excel",
            Self::Parquet => "Parquet",
        })
    }
}

/// What an export writes: a data file, or `INSERT` statements for a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    File(ExportFormat),
    Insert(InsertInto),
}

impl From<ExportFormat> for Output {
    fn from(format: ExportFormat) -> Self {
        Self::File(format)
    }
}

/// Outcome of a successful export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSummary {
    pub rows_written: u64,
    /// `true` when the cursor was read to the end, i.e. the file holds the
    /// complete result and the cursor has no more pages to offer.
    pub cursor_drained: bool,
    /// Excel cells cut to Excel's limit of 32,767 characters; 0 in other formats.
    pub cells_truncated: u64,
}

/// Rows handed to a writer at a time, so a cancel is noticed between batches.
const BATCH_ROWS: usize = 1024;

/// Writes `columns` + `loaded` rows, then every page still pending in
/// `cursor` (if any), to `path` as `output`. `progress` is called with the
/// number of rows written so far after each batch.
///
/// File I/O runs on a blocking thread fed through a small channel, so at most
/// a couple of pages are in memory at any time. The file is written next to
/// `path` and renamed into place at the end: a failed or cancelled export
/// (`cancel`, which returns [`DbError::Cancelled`]) leaves `path` untouched.
pub async fn export(
    path: PathBuf,
    output: impl Into<Output>,
    columns: Arc<[ColumnMeta]>,
    loaded: Arc<Vec<Row>>,
    cursor: Option<Arc<Mutex<QueryCursor>>>,
    cancel: CancellationToken,
    progress: impl Fn(u64) + Send + 'static,
) -> Result<ExportSummary, DbError> {
    let (tx, mut rx) = mpsc::channel::<Vec<Row>>(2);
    let output = output.into();
    let part = partial_path(&path);
    let writer_path = part.clone();
    let writer_cancel = cancel.clone();

    let writer = tokio::task::spawn_blocking(move || -> Result<(u64, u64), DbError> {
        let mut sink = Sink::create(&writer_path, output, &columns)?;
        let mut written: u64 = 0;
        let mut write = |rows: &[Row]| -> Result<(), DbError> {
            if writer_cancel.is_cancelled() {
                return Err(DbError::Cancelled);
            }
            sink.rows(rows)?;
            written += rows.len() as u64;
            progress(written);
            Ok(())
        };
        if loaded.is_empty() {
            write(&[])?;
        }
        for batch in loaded.chunks(BATCH_ROWS) {
            write(batch)?;
        }
        while let Some(rows) = rx.blocking_recv() {
            for batch in rows.chunks(BATCH_ROWS) {
                write(batch)?;
            }
        }
        if writer_cancel.is_cancelled() {
            return Err(DbError::Cancelled);
        }
        let truncated = sink.finish()?;
        Ok((written, truncated))
    });

    let mut cursor_drained = cursor.is_none();
    let mut fetch_error: Option<DbError> = None;
    if let Some(cursor) = cursor {
        let mut cursor = cursor.lock().await;
        loop {
            let page = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(DbError::Cancelled),
                page = cursor.next_page() => page,
            };
            match page {
                Ok(Some(page)) => {
                    // Another result may follow, which is not part of this file.
                    let done = page.done || page.complete;
                    // A send error means the writer failed; its error is reported below.
                    if tx.send(page.rows).await.is_err() {
                        break;
                    }
                    if done {
                        cursor_drained = true;
                        break;
                    }
                }
                Ok(None) => {
                    cursor_drained = true;
                    break;
                }
                Err(error) => {
                    fetch_error = Some(error);
                    break;
                }
            }
        }
    }
    drop(tx);

    // Always join the writer before returning or removing a partial file so
    // no blocking task is orphaned and the file handle is closed first.
    let write_result = writer
        .await
        .map_err(|error| DbError::Internal(format!("export writer task failed: {error}")))
        .and_then(|res| res);

    let result = match (fetch_error, write_result) {
        (Some(error), _) | (None, Err(error)) => Err(error),
        (None, Ok(counts)) => std::fs::rename(&part, &path)
            .map(|()| counts)
            .map_err(DbError::from),
    };
    match result {
        Ok((rows_written, cells_truncated)) => Ok(ExportSummary {
            rows_written,
            cursor_drained,
            cells_truncated,
        }),
        Err(error) => {
            let _ = std::fs::remove_file(&part);
            Err(error)
        }
    }
}

/// `results.xlsx` → `results.xlsx.part`, in the same folder so the final
/// rename stays on one file system.
pub(crate) fn partial_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    path.with_file_name(name)
}

enum Sink {
    Csv(Box<csv::Writer<BufWriter<File>>>),
    Json {
        out: BufWriter<File>,
        /// Column names, already JSON-encoded and made unique.
        keys: Vec<String>,
        lines: bool,
        first: bool,
    },
    Xlsx(Box<xlsx::Writer>),
    Parquet(Box<parquet::Writer>),
    Insert(Box<insert::Writer<BufWriter<File>>>),
}

impl Sink {
    fn create(path: &Path, output: Output, columns: &[ColumnMeta]) -> Result<Self, DbError> {
        let mut out = BufWriter::new(File::create(path)?);
        let format = match output {
            Output::File(format) => format,
            Output::Insert(into) => {
                return Ok(Self::Insert(Box::new(insert::Writer::new(&into, columns, out))))
            }
        };
        Ok(match format {
            ExportFormat::Csv => {
                let mut csv = csv::Writer::from_writer(out);
                csv.write_record(columns.iter().map(|column| column.name.as_str()))?;
                Self::Csv(Box::new(csv))
            }
            ExportFormat::Json | ExportFormat::JsonLines => {
                let lines = format == ExportFormat::JsonLines;
                if !lines {
                    out.write_all(b"[")?;
                }
                Self::Json {
                    out,
                    keys: json_keys(columns),
                    lines,
                    first: true,
                }
            }
            ExportFormat::Xlsx => Self::Xlsx(Box::new(xlsx::Writer::new(out, columns, xlsx::MAX_DATA_ROWS)?)),
            ExportFormat::Parquet => Self::Parquet(Box::new(parquet::Writer::new(out, columns))),
        })
    }

    fn rows(&mut self, rows: &[Row]) -> Result<(), DbError> {
        match self {
            Self::Csv(csv) => {
                for row in rows {
                    for value in row {
                        csv.write_field(value.to_text().as_bytes())?;
                    }
                    // Terminates the record started by the `write_field` calls above.
                    csv.write_record(None::<&[u8]>)?;
                }
            }
            Self::Json {
                out,
                keys,
                lines,
                first,
            } => {
                for row in rows {
                    if !*lines {
                        out.write_all(if *first { b"\n" } else { b",\n" })?;
                    }
                    *first = false;
                    write_json_object(out, keys, row)?;
                    if *lines {
                        out.write_all(b"\n")?;
                    }
                }
            }
            Self::Xlsx(writer) => writer.rows(rows)?,
            Self::Parquet(writer) => writer.rows(rows)?,
            Self::Insert(writer) => writer.rows(rows)?,
        }
        Ok(())
    }

    /// Returns the number of cells cut to fit the format.
    fn finish(self) -> Result<u64, DbError> {
        match self {
            Self::Csv(mut csv) => csv.flush()?,
            Self::Json { mut out, lines, .. } => {
                if !lines {
                    out.write_all(b"\n]\n")?;
                }
                out.flush()?;
            }
            Self::Xlsx(writer) => return writer.finish(),
            Self::Parquet(writer) => writer.finish()?,
            Self::Insert(writer) => {
                writer.finish()?;
            }
        }
        Ok(0)
    }
}

/// One row as a JSON object, with the same keys and value types as a JSON export.
pub fn json_object(columns: &[ColumnMeta], row: &Row) -> Result<String, DbError> {
    let mut out = Vec::new();
    write_json_object(&mut out, &json_keys(columns), row)?;
    String::from_utf8(out).map_err(|error| DbError::Internal(error.to_string()))
}

fn write_json_object(out: &mut impl Write, keys: &[String], row: &Row) -> Result<(), DbError> {
    out.write_all(b"{")?;
    for (index, (key, value)) in keys.iter().zip(row).enumerate() {
        if index > 0 {
            out.write_all(b",")?;
        }
        out.write_all(key.as_bytes())?;
        out.write_all(b":")?;
        write_json_value(out, value)?;
    }
    out.write_all(b"}")?;
    Ok(())
}

/// JSON-encoded object keys, from [`unique_names`].
fn json_keys(columns: &[ColumnMeta]) -> Vec<String> {
    unique_names(columns)
        .into_iter()
        .map(|name| serde_json::Value::String(name).to_string())
        .collect()
}

/// Column names where repeats (`SELECT a.id, b.id`) get a `_2`, `_3`...
/// suffix, so no column is lost when a JSON object or Parquet file is read.
pub(crate) fn unique_names(columns: &[ColumnMeta]) -> Vec<String> {
    let mut seen = HashSet::new();
    columns
        .iter()
        .map(|column| {
            let mut name = column.name.clone();
            let mut suffix = 2;
            while !seen.insert(name.clone()) {
                name = format!("{}_{suffix}", column.name);
                suffix += 1;
            }
            name
        })
        .collect()
}

/// NULL stays `null` and numbers and booleans keep their JSON type. Text,
/// binary data (hex, as in CSV) and non-finite floats, which JSON cannot
/// represent as numbers, become strings.
fn write_json_value(out: &mut impl Write, value: &Value) -> Result<(), DbError> {
    match value {
        Value::Null => out.write_all(b"null")?,
        Value::Bool(b) => write!(out, "{b}")?,
        Value::Int(i) => write!(out, "{i}")?,
        Value::Float(f) if f.is_finite() => serde_json::to_writer(out, f).map_err(std::io::Error::from)?,
        other => serde_json::to_writer(out, other.to_text().as_ref()).map_err(std::io::Error::from)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            type_name: String::new(),
        }
    }

    #[test]
    fn repeated_column_names_get_unique_keys() {
        let columns = [column("id"), column("id_2"), column("id"), column("say \"hi\"")];
        assert_eq!(
            json_keys(&columns),
            [r#""id""#, r#""id_2""#, r#""id_3""#, r#""say \"hi\"""#]
        );
    }

    #[test]
    fn json_values_keep_their_types() {
        let encode = |value: Value| {
            let mut out = Vec::new();
            write_json_value(&mut out, &value).expect("write");
            String::from_utf8(out).expect("utf8")
        };
        assert_eq!(encode(Value::Null), "null");
        assert_eq!(encode(Value::Bool(true)), "true");
        assert_eq!(encode(Value::Int(-7)), "-7");
        assert_eq!(encode(Value::Float(0.5)), "0.5");
        assert_eq!(encode(Value::Float(f64::NAN)), r#""NaN""#);
        assert_eq!(encode(Value::Text("a\n\"b\"".into())), r#""a\n\"b\"""#);
        assert_eq!(encode(Value::Bytes(vec![0xca, 0xfe])), r#""0xcafe""#);
    }

    #[tokio::test]
    async fn export_removes_partial_file_and_joins_writer_on_cursor_error() {
        use tokio_util::sync::CancellationToken;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("partial.csv");
        let columns: Arc<[ColumnMeta]> = Arc::from(vec![column("id")]);
        let (tx, cursor) = QueryCursor::channel(CancellationToken::new());
        let page_columns = Arc::clone(&columns);
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(crate::Page {
                    columns: page_columns,
                    rows: vec![vec![Value::Int(2)]],
                    done: false,
                    rows_affected: None,
                    ..crate::Page::default()
                }))
                .await;
            let _ = tx
                .send(Err(DbError::Internal("simulated page failure".into())))
                .await;
        });

        let result = export(
            path.clone(),
            ExportFormat::Csv,
            columns,
            Arc::new(vec![vec![Value::Int(1)]]),
            Some(Arc::new(Mutex::new(cursor))),
            CancellationToken::new(),
            |_| {},
        )
        .await;

        assert!(matches!(result, Err(DbError::Internal(msg)) if msg.contains("simulated page failure")));
        assert!(!path.exists(), "partial export file should be removed on error");
        assert!(!partial_path(&path).exists());
    }

    /// A cursor that sends `rows`-row pages of increasing ids until nobody reads them.
    fn endless_cursor(columns: &Arc<[ColumnMeta]>, rows: i64) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(CancellationToken::new());
        let columns = Arc::clone(columns);
        tokio::spawn(async move {
            for page in 0.. {
                let page = crate::Page {
                    columns: Arc::clone(&columns),
                    rows: (0..rows).map(|i| vec![Value::Int(page * rows + i)]).collect(),
                    done: false,
                    rows_affected: None,
                    ..crate::Page::default()
                };
                if tx.send(Ok(page)).await.is_err() {
                    break;
                }
            }
        });
        cursor
    }

    #[tokio::test]
    async fn cancelled_export_keeps_the_previous_file_and_leaves_no_partial_one() {
        for format in ExportFormat::ALL {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join(format!("results.{}", format.extension()));
            std::fs::write(&path, "previous export").expect("write");
            let columns: Arc<[ColumnMeta]> = Arc::from(vec![column("id")]);
            let cursor = endless_cursor(&columns, 500);
            let cancel = CancellationToken::new();
            let stop = cancel.clone();
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                export(
                    path.clone(),
                    format,
                    columns,
                    Arc::new(Vec::new()),
                    Some(Arc::new(Mutex::new(cursor))),
                    cancel,
                    move |written| {
                        if written >= 5_000 {
                            stop.cancel();
                        }
                    },
                ),
            )
            .await
            .expect("cancel must stop the export promptly");

            assert!(matches!(result, Err(DbError::Cancelled)), "{format}: {result:?}");
            assert_eq!(std::fs::read_to_string(&path).expect("read"), "previous export");
            assert!(!partial_path(&path).exists(), "{format}");
        }
    }

    #[tokio::test]
    async fn parquet_rejects_a_column_that_changes_type_and_removes_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mixed.parquet");
        let columns: Arc<[ColumnMeta]> = Arc::from(vec![column("value")]);
        let (tx, cursor) = QueryCursor::channel(CancellationToken::new());
        let page_columns = Arc::clone(&columns);
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(crate::Page {
                    columns: page_columns,
                    rows: vec![vec![Value::Text("later text".into())]],
                    done: true,
                    rows_affected: None,
                    ..crate::Page::default()
                }))
                .await;
        });
        let result = export(
            path.clone(),
            ExportFormat::Parquet,
            columns,
            Arc::new(vec![vec![Value::Int(1)], vec![Value::Null]]),
            Some(Arc::new(Mutex::new(cursor))),
            CancellationToken::new(),
            |_| {},
        )
        .await;
        assert!(
            matches!(&result, Err(DbError::Export(msg)) if msg.contains("\"value\" holds integers")),
            "{result:?}"
        );
        assert!(!path.exists() && !partial_path(&path).exists());
    }

    #[test]
    fn excel_splits_rows_past_the_sheet_limit_and_neutralizes_formulas() {
        use std::io::Read;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("split.xlsx");
        let columns = [column("id"), column("note")];
        let out = BufWriter::new(File::create(&path).expect("create"));
        let mut writer = xlsx::Writer::new(out, &columns, 2).expect("writer");
        let rows: Vec<Row> = (1..=5)
            .map(|i| {
                vec![
                    Value::Int(i),
                    Value::Text(format!("=HYPERLINK(\"http://x/{i}\")")),
                ]
            })
            .collect();
        writer.rows(&rows).expect("rows");
        assert_eq!(writer.finish().expect("finish"), 0);

        let mut archive = zip::ZipArchive::new(File::open(&path).expect("open")).expect("zip");
        let mut part = |name: &str| {
            let mut text = String::new();
            archive
                .by_name(name)
                .expect(name)
                .read_to_string(&mut text)
                .expect("read");
            text
        };
        let workbook = part("xl/workbook.xml");
        for name in ["Results", "Results 2", "Results 3"] {
            assert!(workbook.contains(&format!("name=\"{name}\"")), "{workbook}");
        }
        let last = part("xl/worksheets/sheet3.xml");
        assert!(
            last.contains("<t>id</t>"),
            "every sheet repeats the header: {last}"
        );
        assert!(last.contains("<v>5</v>"));
        assert!(last.contains("<autoFilter ref=\"A1:B2\"/>"), "{last}");
        assert!(
            !last.contains("<f>"),
            "database text must never become a formula: {last}"
        );
    }
}
