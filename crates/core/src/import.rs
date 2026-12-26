//! CSV import: separator and header detection, a preview with inferred
//! column types, and a streaming import that runs in one transaction.
//!
//! The file is read on a blocking thread and handed to the driver in small
//! batches, so memory stays flat whatever the file size. The driver commits
//! only after the reader reports the end of the file; any parse error,
//! database error or cancellation rolls everything back.

mod source;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::DriverKind;
use crate::driver::DatabaseDriver;
use crate::error::DbError;
use crate::types::{base_type, Row, TableRef, Value};
use source::Source;

/// Rows shown in the preview (besides the header).
pub const PREVIEW_ROWS: usize = 100;
/// Rows handed to the driver at a time.
const BATCH_ROWS: usize = 500;
/// Separators tried by the detection, most common first.
pub const DELIMITERS: [u8; 4] = *b",;\t|";

/// Type a CSV column is converted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    Text,
    Integer,
    Decimal,
    Boolean,
    Date,
    DateTime,
}

impl ColumnType {
    pub const ALL: [Self; 6] = [
        Self::Text,
        Self::Integer,
        Self::Decimal,
        Self::Boolean,
        Self::Date,
        Self::DateTime,
    ];

    /// Column type for `CREATE TABLE` on `driver`.
    pub fn sql_type(self, driver: DriverKind) -> &'static str {
        match (driver, self) {
            (DriverKind::Sqlite | DriverKind::LibSql, Self::Text) => "TEXT",
            (DriverKind::Sqlite | DriverKind::LibSql, Self::Integer) => "INTEGER",
            (DriverKind::Sqlite | DriverKind::LibSql, Self::Decimal) => "REAL",
            (DriverKind::Sqlite | DriverKind::LibSql, Self::Boolean) => "BOOLEAN",
            (DriverKind::Sqlite | DriverKind::LibSql, Self::Date) => "DATE",
            (DriverKind::Sqlite | DriverKind::LibSql, Self::DateTime) => "DATETIME",
            (DriverKind::MySql, Self::Text) => "LONGTEXT",
            (DriverKind::MySql, Self::Integer) => "BIGINT",
            (DriverKind::MySql, Self::Decimal) => "DOUBLE",
            (DriverKind::MySql, Self::Boolean) => "BOOLEAN",
            (DriverKind::MySql, Self::Date) => "DATE",
            (DriverKind::MySql, Self::DateTime) => "DATETIME",
            (DriverKind::SqlServer, Self::Text) => "NVARCHAR(MAX)",
            (DriverKind::SqlServer, Self::Integer) => "BIGINT",
            (DriverKind::SqlServer, Self::Decimal) => "FLOAT",
            (DriverKind::SqlServer, Self::Boolean) => "BIT",
            (DriverKind::SqlServer, Self::Date) => "DATE",
            (DriverKind::SqlServer, Self::DateTime) => "DATETIME2",
            (DriverKind::ClickHouse, Self::Text) => "String",
            (DriverKind::ClickHouse, Self::Integer) => "Nullable(Int64)",
            (DriverKind::ClickHouse, Self::Decimal) => "Nullable(Float64)",
            (DriverKind::ClickHouse, Self::Boolean) => "Nullable(Bool)",
            (DriverKind::ClickHouse, Self::Date) => "Nullable(Date32)",
            (DriverKind::ClickHouse, Self::DateTime) => "Nullable(DateTime64(6))",
            // CLOB would take longer text, but Oracle cannot sort, group or compare it.
            (DriverKind::Oracle, Self::Text) => "VARCHAR2(4000)",
            (DriverKind::Oracle, Self::Integer) => "NUMBER(19)",
            (DriverKind::Oracle, Self::Decimal) => "NUMBER",
            // BOOLEAN needs Oracle 23ai.
            (DriverKind::Oracle, Self::Boolean) => "NUMBER(1)",
            (DriverKind::Oracle, Self::Date) => "DATE",
            (DriverKind::Oracle, Self::DateTime) => "TIMESTAMP",
            (DriverKind::DuckDb | DriverKind::Postgres, Self::Text) => "text",
            (DriverKind::DuckDb | DriverKind::Postgres, Self::Integer) => "bigint",
            (DriverKind::DuckDb | DriverKind::Postgres, Self::Decimal) => "double precision",
            (DriverKind::DuckDb | DriverKind::Postgres, Self::Boolean) => "boolean",
            (DriverKind::DuckDb | DriverKind::Postgres, Self::Date) => "date",
            (DriverKind::DuckDb | DriverKind::Postgres, Self::DateTime) => "timestamp",
        }
    }

    /// Converts one CSV field. Empty fields are NULL, except in text columns
    /// where they stay empty strings.
    pub fn parse(self, field: &str) -> Result<Value, String> {
        if self == Self::Text {
            return Ok(Value::Text(field.to_owned()));
        }
        let field = field.trim();
        if field.is_empty() {
            return Ok(Value::Null);
        }
        let parsed = match self {
            Self::Text => None,
            Self::Integer => field.parse::<i64>().ok().map(Value::Int),
            // Kept as text so `numeric` columns get every digit; SQLite's
            // REAL affinity and PostgreSQL both convert it on insert.
            Self::Decimal => field
                .parse::<f64>()
                .is_ok_and(f64::is_finite)
                .then(|| Value::Text(field.to_owned())),
            Self::Boolean => parse_bool(field).map(Value::Bool),
            Self::Date => is_date(field).then(|| Value::Text(field.to_owned())),
            Self::DateTime => is_date_time(field).then(|| Value::Text(field.to_owned())),
        };
        parsed.ok_or_else(|| format!("{field:?} is not {}", self.described()))
    }

    fn described(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Integer => "a whole number",
            Self::Decimal => "a number",
            Self::Boolean => "true or false",
            Self::Date => "a date (YYYY-MM-DD)",
            Self::DateTime => "a date and time (YYYY-MM-DD HH:MM[:SS])",
        }
    }

    /// The conversion for an existing column declared as `sql_type`.
    pub fn for_sql_type(driver: Option<DriverKind>, sql_type: &str) -> Self {
        let name = base_type(sql_type).to_ascii_lowercase();
        if driver == Some(DriverKind::Oracle) && name.starts_with("number") {
            // `NUMBER(5)` and `NUMBER(*,0)` have no decimals; `NUMBER` can.
            let whole = name.ends_with(",0)") || (name.ends_with(')') && !name.contains(','));
            return if whole { Self::Integer } else { Self::Decimal };
        }
        if driver == Some(DriverKind::Oracle) && name == "date" {
            // It also holds a time, so the server checks the text.
            return Self::Text;
        }
        if ["array(", "map(", "tuple(", "enum"]
            .iter()
            .any(|kind| name.starts_with(kind))
        {
            // `Array(Int32)` and `enum('int')` are not numbers.
            Self::Text
        } else if name.contains("bool") {
            Self::Boolean
        } else if name.contains("int") && !name.contains("interval") && !name.contains("point") {
            Self::Integer
        } else if name.contains("timestamp") || name.contains("datetime") {
            Self::DateTime
        } else if name == "date" || name == "date32" {
            Self::Date
        } else if ["real", "floa", "doub", "numeric", "decimal", "money"]
            .iter()
            .any(|kind| name.contains(kind))
        {
            Self::Decimal
        } else {
            Self::Text
        }
    }

    /// The narrowest type every non-empty value fits. Numbers with leading
    /// zeros (codes, phone numbers) stay text so the zeros are not lost.
    pub fn infer<'a>(values: impl Iterator<Item = &'a str> + Clone) -> Self {
        let mut present = values.map(str::trim).filter(|value| !value.is_empty()).peekable();
        if present.peek().is_none() {
            return Self::Text;
        }
        let leading_zero = present.clone().any(|value| {
            let digits = value.trim_start_matches(['-', '+']);
            digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.")
        });
        let fits = |kind: Self| present.clone().all(|value| kind.parse(value).is_ok());
        [
            Self::Integer,
            Self::Decimal,
            Self::Boolean,
            Self::Date,
            Self::DateTime,
        ]
        .into_iter()
        .filter(|kind| !(leading_zero && matches!(kind, Self::Integer | Self::Decimal)))
        .find(|&kind| fits(kind))
        .unwrap_or(Self::Text)
    }
}

impl fmt::Display for ColumnType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text => "Text",
            Self::Integer => "Integer",
            Self::Decimal => "Decimal",
            Self::Boolean => "Boolean",
            Self::Date => "Date",
            Self::DateTime => "Date & time",
        })
    }
}

fn parse_bool(field: &str) -> Option<bool> {
    match field.to_ascii_lowercase().as_str() {
        "true" | "t" | "yes" | "y" => Some(true),
        "false" | "f" | "no" | "n" => Some(false),
        _ => None,
    }
}

/// `YYYY-MM-DD` with a plausible month and day.
fn is_date(field: &str) -> bool {
    let bytes = field.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let number = |range: std::ops::Range<usize>| {
        field
            .get(range)
            .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|part| part.parse::<u32>().ok())
    };
    matches!(
        (number(0..4), number(5..7), number(8..10)),
        (Some(_), Some(1..=12), Some(1..=31))
    )
}

/// A date, `T` or a space, then `HH:MM`, optionally `:SS`, fractions and a zone.
fn is_date_time(field: &str) -> bool {
    let (Some(date), Some(separator), Some(time)) = (field.get(..10), field.get(10..11), field.get(11..))
    else {
        return false;
    };
    let clock = time.as_bytes();
    is_date(date)
        && (separator == "T" || separator == " ")
        && clock.len() >= 5
        && clock[2] == b':'
        && clock[..2].iter().chain(&clock[3..5]).all(u8::is_ascii_digit)
}

/// What the user sees before importing.
#[derive(Debug, Clone, PartialEq)]
pub struct CsvPreview {
    pub delimiter: u8,
    pub has_header: bool,
    /// Column names: the header row, or `column_1`, `column_2`... without one.
    pub headers: Vec<String>,
    /// Up to [`PREVIEW_ROWS`] data rows, padded to the number of columns.
    pub rows: Vec<Vec<String>>,
    pub types: Vec<ColumnType>,
    pub file_size: u64,
}

/// Reads the start of `path`. With `options` as `None` the separator and the
/// header row are detected; otherwise `(delimiter, has_header)` is used.
pub fn preview(path: &Path, options: Option<(u8, bool)>) -> Result<CsvPreview, DbError> {
    let file_size = std::fs::metadata(path)?.len();
    let delimiter = match options {
        Some((delimiter, _)) => delimiter,
        None => detect_delimiter(path)?,
    };
    let mut records = Vec::with_capacity(PREVIEW_ROWS + 1);
    let mut csv = reader(path, delimiter)?;
    let offset = csv.get_ref().line_offset();
    for record in csv.records().take(PREVIEW_ROWS + 1) {
        let record = record.map_err(|error| read_error(error, offset))?;
        records.push(record.iter().map(str::to_owned).collect::<Vec<_>>());
    }
    let has_header = match options {
        Some((_, has_header)) => has_header,
        None => detect_header(&records),
    };
    let width = records.iter().map(Vec::len).max().unwrap_or(0);
    for record in &mut records {
        record.resize(width, String::new());
    }
    let headers = if has_header && !records.is_empty() {
        column_names(&records.remove(0))
    } else {
        (1..=width).map(|n| format!("column_{n}")).collect()
    };
    records.truncate(PREVIEW_ROWS);
    let types = (0..width)
        .map(|column| ColumnType::infer(records.iter().map(|row| row[column].as_str())))
        .collect();
    Ok(CsvPreview {
        delimiter,
        has_header,
        headers,
        rows: records,
        types,
        file_size,
    })
}

fn reader(path: &Path, delimiter: u8) -> Result<csv::Reader<Source>, DbError> {
    Ok(csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(Source::open(path)?))
}

/// Spells out the usual cause of bad UTF-8: a CSV saved in a legacy code
/// page (Excel's plain "CSV" on Windows).
fn read_error(error: csv::Error, offset: u64) -> DbError {
    match error.kind() {
        csv::ErrorKind::Utf8 { pos, .. } => DbError::Import(format!(
            "line {} is not UTF-8 text: save the file as \"CSV UTF-8\" and try again",
            pos.as_ref().map_or(1, csv::Position::line) + offset
        )),
        _ => DbError::Csv(error),
    }
}

/// The separator that splits the first lines into the same number (> 1) of
/// fields most consistently; `,` if none does.
fn detect_delimiter(path: &Path) -> Result<u8, DbError> {
    let mut best = (0, 0, b',');
    for delimiter in DELIMITERS {
        let mut counts = Vec::new();
        let mut csv = reader(path, delimiter)?;
        if let Some(declared) = csv.get_ref().delimiter {
            return Ok(declared);
        }
        for record in csv.records().take(50) {
            match record {
                Ok(record) => counts.push(record.len()),
                // Bad UTF-8 is reported by the preview itself.
                Err(_) => break,
            }
        }
        let Some(&mode) = counts
            .iter()
            .max_by_key(|&&n| counts.iter().filter(|&&m| m == n).count())
        else {
            continue;
        };
        let consistent = counts.iter().filter(|&&n| n == mode).count();
        if mode > 1 && (consistent, mode) > (best.0, best.1) {
            best = (consistent, mode, delimiter);
        }
    }
    Ok(best.2)
}

/// A first row of non-numeric names (empty cells allowed) that do not occur
/// again in their columns, or that do not fit a column's type, is a header.
fn detect_header(records: &[Vec<String>]) -> bool {
    let Some((first, rest)) = records.split_first() else {
        return false;
    };
    let looks_like_names = first.iter().any(|cell| !cell.trim().is_empty())
        && first.iter().all(|cell| {
            let cell = cell.trim();
            cell.is_empty() || cell.parse::<f64>().is_err()
        });
    if !looks_like_names {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    first.iter().enumerate().any(|(column, name)| {
        let values = rest.iter().filter_map(|row| row.get(column).map(String::as_str));
        let kind = ColumnType::infer(values.clone());
        (kind != ColumnType::Text && kind.parse(name).is_err()) || !values.clone().any(|value| value == name)
    })
}

/// Header cells as column names: trimmed, `column_N` when empty, and made
/// unique with a `_2`, `_3`... suffix.
fn column_names(header: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(header.len());
    for (index, cell) in header.iter().enumerate() {
        let base = match cell.trim() {
            "" => format!("column_{}", index + 1),
            name => name.to_owned(),
        };
        let mut name = base.clone();
        let mut suffix = 2;
        while names.iter().any(|taken| taken.eq_ignore_ascii_case(&name)) {
            name = format!("{base}_{suffix}");
            suffix += 1;
        }
        names.push(name);
    }
    names
}

/// One column to import: which CSV field, into which table column, as what.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportColumn {
    /// Index of the field in each CSV record.
    pub source: usize,
    /// Column of the target table.
    pub name: String,
    pub kind: ColumnType,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportPlan {
    pub path: PathBuf,
    pub delimiter: u8,
    pub has_header: bool,
    pub table: TableRef,
    /// Create `table` first (in the same transaction).
    pub create: bool,
    pub columns: Vec<ImportColumn>,
}

impl ImportPlan {
    pub fn create_sql(&self, driver: DriverKind) -> String {
        let columns: Vec<String> = self
            .columns
            .iter()
            .map(|column| format!("{} {}", driver.quote(&column.name), column.kind.sql_type(driver)))
            .collect();
        // ClickHouse needs to know how to store and sort the rows: here, in file order.
        let storage = if driver == DriverKind::ClickHouse {
            " ENGINE = MergeTree ORDER BY tuple()"
        } else {
            ""
        };
        format!(
            "CREATE TABLE {} ({}){storage}",
            self.table.sql_name_for(driver),
            columns.join(", ")
        )
    }
}

/// How far an import got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportProgress {
    pub rows: u64,
    pub bytes: u64,
    pub total_bytes: u64,
}

/// What the CSV reader hands to the driver. The driver commits only on
/// `Done`; a closed channel without it means the reader died.
#[derive(Debug)]
pub enum ImportBatch {
    Rows(Vec<Row>),
    Done,
    Failed(DbError),
}

/// Imports the whole file as planned in one transaction and returns the
/// number of rows written. `progress` is called after each batch.
pub async fn import_csv(
    driver: Arc<dyn DatabaseDriver>,
    plan: ImportPlan,
    cancel: CancellationToken,
    progress: impl Fn(ImportProgress) + Send + 'static,
) -> Result<u64, DbError> {
    if driver.is_read_only() {
        return Err(DbError::ReadOnly);
    }
    if plan.columns.is_empty() {
        return Err(DbError::Import(String::from(
            "choose at least one column to import",
        )));
    }
    let setup = plan.create.then(|| plan.create_sql(driver.kind()));
    let names: Vec<String> = plan.columns.iter().map(|column| column.name.clone()).collect();
    let (tx, rx) = mpsc::channel(2);
    let reader_cancel = cancel.clone();
    let table = plan.table.clone();
    let reader = tokio::task::spawn_blocking(move || {
        let outcome = read_batches(&plan, &tx, &reader_cancel, &progress);
        let last = match outcome {
            Ok(()) => ImportBatch::Done,
            Err(error) => ImportBatch::Failed(error),
        };
        // The driver may have stopped already (database error, cancel).
        let _ = tx.blocking_send(last);
    });
    let result = driver.import(setup, &table, &names, rx, &cancel).await;
    // The reader stops on its own once the channel is closed.
    let _ = reader.await;
    result
}

fn read_batches(
    plan: &ImportPlan,
    tx: &mpsc::Sender<ImportBatch>,
    cancel: &CancellationToken,
    progress: &impl Fn(ImportProgress),
) -> Result<(), DbError> {
    let total_bytes = std::fs::metadata(&plan.path)?.len();
    let mut reader = reader(&plan.path, plan.delimiter)?;
    let offset = reader.get_ref().line_offset();
    let mut record = csv::StringRecord::new();
    let mut batch = Vec::with_capacity(BATCH_ROWS);
    let mut rows: u64 = 0;
    let mut first = true;
    while reader
        .read_record(&mut record)
        .map_err(|error| read_error(error, offset))?
    {
        if std::mem::take(&mut first) && plan.has_header {
            continue;
        }
        let line = record.position().map_or(0, csv::Position::line) + offset;
        let row = plan
            .columns
            .iter()
            .map(|column| {
                let field = record.get(column.source).unwrap_or_default();
                column.kind.parse(field).map_err(|problem| {
                    DbError::Import(format!("line {line}, column {:?}: {problem}", column.name))
                })
            })
            .collect::<Result<Row, DbError>>()?;
        batch.push(row);
        rows += 1;
        if batch.len() == BATCH_ROWS {
            if cancel.is_cancelled() {
                return Err(DbError::Cancelled);
            }
            if tx
                .blocking_send(ImportBatch::Rows(std::mem::take(&mut batch)))
                .is_err()
            {
                return Ok(());
            }
            progress(ImportProgress {
                rows,
                bytes: reader.get_ref().progress(reader.position().byte()),
                total_bytes,
            });
        }
    }
    if !batch.is_empty() && tx.blocking_send(ImportBatch::Rows(batch)).is_err() {
        return Ok(());
    }
    progress(ImportProgress {
        rows,
        bytes: total_bytes,
        total_bytes,
    });
    Ok(())
}

/// What a driver does with the next message from the reader.
pub(crate) enum Next {
    Rows(Vec<Row>),
    Commit,
}

/// Waits for the reader; errors (including a reader that died, and
/// cancellation) mean the driver must roll back.
pub(crate) async fn recv_batch(
    rows: &mut mpsc::Receiver<ImportBatch>,
    cancel: &CancellationToken,
) -> Result<Next, DbError> {
    let batch = loop {
        let batch = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DbError::Cancelled),
            batch = rows.recv() => batch,
        };
        // An empty table comes as a batch without rows, which not every driver can send.
        if !matches!(&batch, Some(ImportBatch::Rows(rows)) if rows.is_empty()) {
            break batch;
        }
    };
    match batch {
        Some(ImportBatch::Rows(rows)) => Ok(Next::Rows(rows)),
        Some(ImportBatch::Done) => Ok(Next::Commit),
        Some(ImportBatch::Failed(error)) => Err(error),
        None => Err(DbError::Internal(String::from("the reader stopped unexpectedly"))),
    }
}

/// Encodes rows for PostgreSQL `COPY ... (FORMAT csv)`: NULL is an unquoted
/// empty field, text is always quoted so an empty string stays empty.
pub(crate) fn copy_csv(rows: &[Row]) -> Vec<u8> {
    let mut out = String::new();
    for row in rows {
        for (index, value) in row.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            match value {
                Value::Null => {}
                Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                Value::Int(i) => out.push_str(&i.to_string()),
                Value::Float(f) => out.push_str(&f.to_string()),
                Value::Text(text) => {
                    out.push('"');
                    out.push_str(&text.replace('"', "\"\""));
                    out.push('"');
                }
                Value::Bytes(bytes) => {
                    out.push_str("\\x");
                    for byte in bytes {
                        out.push_str(&format!("{byte:02x}"));
                    }
                }
            }
        }
        out.push('\n');
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn csv_file(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("data.csv");
        File::create(&path)
            .and_then(|mut file| file.write_all(contents.as_bytes()))
            .expect("write csv");
        (dir, path)
    }

    #[test]
    fn detects_separator_header_and_types() {
        let (_dir, path) = csv_file(
            "\u{feff}id;name;price;active;born;zip\n\
             1;Ann;9.5;yes;2001-02-03;01234\n\
             2;\"Bo; Jr\";10;no;;00042\n",
        );
        let preview = preview(&path, None).expect("preview");
        assert_eq!(preview.delimiter, b';');
        assert!(preview.has_header);
        assert_eq!(preview.headers, ["id", "name", "price", "active", "born", "zip"]);
        assert_eq!(preview.rows[1][1], "Bo; Jr");
        use ColumnType::*;
        assert_eq!(preview.types, [Integer, Text, Decimal, Boolean, Date, Text]);
    }

    #[test]
    fn headerless_files_get_generated_names() {
        let (_dir, path) = csv_file("1,2\n3,4\n5\n");
        let preview = preview(&path, None).expect("preview");
        assert_eq!(preview.delimiter, b',');
        assert!(!preview.has_header);
        assert_eq!(preview.headers, ["column_1", "column_2"]);
        assert_eq!(preview.rows, [["1", "2"], ["3", "4"], ["5", ""]]);

        let forced = super::preview(&path, Some((b',', true))).expect("preview");
        assert_eq!(forced.headers, ["1", "2"]);
        assert_eq!(forced.rows.len(), 2);
    }

    #[test]
    fn tab_and_pipe_separators_and_duplicate_names() {
        let (_dir, path) = csv_file("a\ta\t\n1\t2\t3\n");
        let preview = preview(&path, None).expect("preview");
        assert_eq!(preview.delimiter, b'\t');
        assert_eq!(preview.headers, ["a", "a_2", "column_3"]);
        let (_dir, path) = csv_file("x|y\nfoo|bar\nbaz|qux\n");
        assert_eq!(super::preview(&path, None).expect("preview").delimiter, b'|');
    }

    #[test]
    fn spreadsheet_separator_is_metadata_even_when_overriding_the_preview() {
        let (_dir, path) = csv_file("\u{feff}SEP=;\r\nid;note\r\n1;a,b,c,d\r\n2;e,f,g,h\r\n");
        let detected = preview(&path, None).expect("detect");
        assert_eq!(detected.delimiter, b';');
        assert_eq!(detected.headers, ["id", "note"]);
        assert_eq!(detected.rows[0], ["1", "a,b,c,d"]);
        let forced = preview(&path, Some((b',', false))).expect("override");
        assert_eq!(forced.rows[0][0], "id;note");
        assert_eq!(forced.rows[1], ["1;a", "b", "c", "d"]);
    }

    #[test]
    fn leaves_ordinary_separator_data_intact() {
        for first in ["sep=;extra", "sep=@", "sep=", "\"sep=;\""] {
            let (_dir, path) = csv_file(&format!("{first}\nsep=;\n"));
            let data = preview(&path, Some((b',', false))).expect("data");
            assert_eq!(data.rows[0][0], first.trim_matches('"'));
            assert_eq!(data.rows[1][0], "sep=;");
        }
    }

    #[test]
    fn reads_big_endian_unicode_text_without_a_header() {
        let (_dir, path) = csv_file("");
        let text = "\u{feff}1\t\"Júlia\t東京\"\r\n2\t🦫\r\n";
        std::fs::write(
            &path,
            text.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>(),
        )
        .expect("write");
        let data = preview(&path, None).expect("preview");
        assert_eq!(data.delimiter, b'\t');
        assert!(!data.has_header);
        assert_eq!(data.rows, [["1", "Júlia\t東京"], ["2", "🦫"]]);
    }

    #[test]
    fn rejects_invalid_utf16_instead_of_inserting_replacement_characters() {
        let (_dir, path) = csv_file("");
        for bytes in [&b"\xff\xfea\0b"[..], b"\xfe\xff\xdc\0", b"\xff\xfe\0\xd8x\0"] {
            std::fs::write(&path, bytes).expect("write");
            let error = preview(&path, None).expect_err("malformed").to_string();
            assert!(error.contains("invalid UTF-16"), "{error}");
        }
    }

    #[test]
    fn legacy_encodings_are_explained() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("latin1.csv");
        // "Població;Nom" and "Girona;Àngels" in Windows-1252.
        std::fs::write(&path, b"Poblaci\xf3;Nom\r\nGirona;\xc0ngels\r\n").expect("write csv");
        let error = preview(&path, None).expect_err("not UTF-8").to_string();
        assert_eq!(
            error,
            "line 1 is not UTF-8 text: save the file as \"CSV UTF-8\" and try again"
        );
    }

    #[test]
    fn fields_parse_by_type() {
        use ColumnType::*;
        assert_eq!(Integer.parse(" 42 "), Ok(Value::Int(42)));
        assert_eq!(Integer.parse(""), Ok(Value::Null));
        assert!(Integer.parse("4.2").is_err());
        assert_eq!(Decimal.parse(" -1.5e3"), Ok(Value::Text("-1.5e3".into())));
        assert!(Decimal.parse("NaN").is_err());
        assert_eq!(Boolean.parse("Yes"), Ok(Value::Bool(true)));
        assert!(Date.parse("2024-13-01").is_err());
        assert_eq!(
            DateTime.parse("2024-01-02T03:04:05Z"),
            Ok(Value::Text("2024-01-02T03:04:05Z".into()))
        );
        assert!(DateTime.parse("2024-01-02").is_err());
        assert_eq!(Text.parse(""), Ok(Value::Text(String::new())));
        assert_eq!(
            Integer.parse("abc"),
            Err(String::from("\"abc\" is not a whole number"))
        );
    }

    #[test]
    fn existing_column_types_pick_a_conversion() {
        use ColumnType::*;
        let cases = [
            ("INTEGER", Integer),
            ("bigint", Integer),
            ("numeric(12,2)", Decimal),
            ("double precision", Decimal),
            ("boolean", Boolean),
            ("date", Date),
            ("timestamp with time zone", DateTime),
            ("DATETIME", DateTime),
            ("interval", Text),
            ("character varying", Text),
            ("Nullable(Int64)", Integer),
            ("LowCardinality(Nullable(String))", Text),
            ("Nullable(DateTime64(3, 'UTC'))", DateTime),
            ("Date32", Date),
            ("Array(Int32)", Text),
            ("Enum8('int' = 1)", Text),
            ("", Text),
        ];
        for (sql_type, kind) in cases {
            assert_eq!(ColumnType::for_sql_type(None, sql_type), kind, "{sql_type}");
        }
        for (sql_type, kind) in [
            ("NUMBER", Decimal),
            ("NUMBER(5,2)", Decimal),
            ("NUMBER(5)", Integer),
            ("NUMBER(*,0)", Integer),
            ("DATE", Text),
            ("BINARY_DOUBLE", Decimal),
            ("TIMESTAMP(6)", DateTime),
            ("VARCHAR2(20 CHAR)", Text),
        ] {
            let found = ColumnType::for_sql_type(Some(DriverKind::Oracle), sql_type);
            assert_eq!(found, kind, "{sql_type}");
        }
    }

    #[test]
    fn create_sql_quotes_names_per_driver() {
        let plan = ImportPlan {
            path: PathBuf::new(),
            delimiter: b',',
            has_header: true,
            table: TableRef {
                schema: None,
                name: "my data".into(),
            },
            create: true,
            columns: vec![
                ImportColumn {
                    source: 0,
                    name: "Id".into(),
                    kind: ColumnType::Integer,
                },
                ImportColumn {
                    source: 2,
                    name: "when \"x\"".into(),
                    kind: ColumnType::DateTime,
                },
            ],
        };
        assert_eq!(
            plan.create_sql(DriverKind::Sqlite),
            r#"CREATE TABLE "my data" ("Id" INTEGER, "when ""x""" DATETIME)"#
        );
        assert_eq!(
            plan.create_sql(DriverKind::Postgres),
            r#"CREATE TABLE "my data" ("Id" bigint, "when ""x""" timestamp)"#
        );
    }

    #[test]
    fn copy_rows_keep_null_apart_from_empty_text() {
        let rows = vec![vec![
            Value::Null,
            Value::Text(String::new()),
            Value::Text("a\"b,c".into()),
        ]];
        assert_eq!(copy_csv(&rows), b",\"\",\"a\"\"b,c\"\n");
    }

    #[tokio::test]
    async fn empty_batches_never_reach_a_driver() {
        let (batches, mut rows) = mpsc::channel(3);
        for batch in [
            ImportBatch::Rows(Vec::new()),
            ImportBatch::Rows(vec![vec![Value::Null]]),
            ImportBatch::Done,
        ] {
            assert!(batches.send(batch).await.is_ok());
        }
        let cancel = CancellationToken::new();
        assert!(matches!(recv_batch(&mut rows, &cancel).await, Ok(Next::Rows(rows)) if rows.len() == 1));
        assert!(matches!(recv_batch(&mut rows, &cancel).await, Ok(Next::Commit)));
    }
}
