//! CSV, JSON and JSON Lines export that streams rows to disk instead of
//! collecting them in RAM.

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex};

use crate::error::DbError;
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
}

impl ExportFormat {
    pub const ALL: [Self; 3] = [Self::Csv, Self::Json, Self::JsonLines];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::JsonLines => "jsonl",
        }
    }
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::JsonLines => "JSON Lines",
        })
    }
}

/// Outcome of a successful export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSummary {
    pub rows_written: u64,
    /// `true` when the cursor was read to the end, i.e. the file holds the
    /// complete result and the cursor has no more pages to offer.
    pub cursor_drained: bool,
}

/// Writes `columns` + `loaded` rows, then every page still pending in
/// `cursor` (if any), to `path` in `format`. `progress` is called with the
/// number of rows written so far after the loaded rows and after each page.
///
/// File I/O runs on a blocking thread fed through a small channel, so at most
/// a couple of pages are in memory at any time.
pub async fn export(
    path: PathBuf,
    format: ExportFormat,
    columns: Arc<[ColumnMeta]>,
    loaded: Arc<Vec<Row>>,
    cursor: Option<Arc<Mutex<QueryCursor>>>,
    progress: impl Fn(u64) + Send + 'static,
) -> Result<ExportSummary, DbError> {
    let (tx, mut rx) = mpsc::channel::<Vec<Row>>(2);
    let writer_path = path.clone();

    let writer = tokio::task::spawn_blocking(move || -> Result<u64, DbError> {
        let mut sink = Sink::create(&writer_path, format, &columns)?;
        let mut written: u64 = 0;
        for row in loaded.iter() {
            sink.row(row)?;
            written += 1;
        }
        progress(written);
        while let Some(rows) = rx.blocking_recv() {
            for row in &rows {
                sink.row(row)?;
                written += 1;
            }
            progress(written);
        }
        sink.finish()?;
        Ok(written)
    });

    let mut cursor_drained = cursor.is_none();
    let mut fetch_error: Option<DbError> = None;
    if let Some(cursor) = cursor {
        let mut cursor = cursor.lock().await;
        loop {
            match cursor.next_page().await {
                Ok(Some(page)) => {
                    let done = page.done;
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

    if let Some(error) = fetch_error {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }

    let rows_written = match write_result {
        Ok(rows) => rows,
        Err(error) => {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
    };
    Ok(ExportSummary {
        rows_written,
        cursor_drained,
    })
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
}

impl Sink {
    fn create(path: &Path, format: ExportFormat, columns: &[ColumnMeta]) -> Result<Self, DbError> {
        let mut out = BufWriter::new(File::create(path)?);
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
        })
    }

    fn row(&mut self, row: &Row) -> Result<(), DbError> {
        match self {
            Self::Csv(csv) => {
                for value in row {
                    csv.write_field(value.to_text().as_bytes())?;
                }
                // Terminates the record started by the `write_field` calls above.
                csv.write_record(None::<&[u8]>)?;
            }
            Self::Json {
                out,
                keys,
                lines,
                first,
            } => {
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
        Ok(())
    }

    fn finish(self) -> Result<(), DbError> {
        match self {
            Self::Csv(mut csv) => csv.flush()?,
            Self::Json { mut out, lines, .. } => {
                if !lines {
                    out.write_all(b"\n]\n")?;
                }
                out.flush()?;
            }
        }
        Ok(())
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

/// JSON-encoded object keys. Repeated names (`SELECT a.id, b.id`) get a
/// `_2`, `_3`... suffix so no column is lost when the object is parsed.
fn json_keys(columns: &[ColumnMeta]) -> Vec<String> {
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
            serde_json::Value::String(name).to_string()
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
            |_| {},
        )
        .await;

        assert!(matches!(result, Err(DbError::Internal(msg)) if msg.contains("simulated page failure")));
        assert!(!path.exists(), "partial export file should be removed on error");
    }
}
