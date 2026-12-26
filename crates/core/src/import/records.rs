//! Reads the rows of any supported file, one after the other.

use std::path::Path;

use calamine::{open_workbook_auto, Data, Reader, SheetType};
use duckdb::arrow::array::{Array, AsArray};
use duckdb::{Config, Connection};

use super::{csv_reader, read_error, ColumnType, Options};
use crate::config::DriverKind;
use crate::error::DbError;
use crate::types::quote_identifier;

/// How a file is read, from its extension. Anything unknown is CSV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    /// Excel and OpenDocument workbooks.
    Workbook,
    Json,
    Parquet,
}

impl Format {
    pub fn of(path: &Path) -> Self {
        let extension = path.extension().and_then(|extension| extension.to_str());
        match extension.unwrap_or_default().to_ascii_lowercase().as_str() {
            "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => Self::Workbook,
            "json" | "jsonl" | "ndjson" => Self::Json,
            "parquet" | "pq" => Self::Parquet,
            _ => Self::Csv,
        }
    }

    /// The column names can be a row of the file, which the user may confirm.
    pub fn has_header_row(self) -> bool {
        matches!(self, Self::Csv | Self::Workbook)
    }
}

/// One row of the file. Its values live only until the next row is read.
pub(super) struct Record<'a> {
    values: Values<'a>,
    /// The line, sheet row or record, counted from 1.
    number: u64,
    /// Bytes read so far, when known.
    pub bytes: Option<u64>,
}

enum Values<'a> {
    Csv(&'a csv::StringRecord),
    Cells(&'a [Option<String>]),
}

impl Record<'_> {
    pub fn len(&self) -> usize {
        match self.values {
            Values::Csv(record) => record.len(),
            Values::Cells(cells) => cells.len(),
        }
    }

    /// `None` is NULL. A CSV file has only empty fields.
    pub fn get(&self, index: usize) -> Option<&str> {
        match self.values {
            Values::Csv(record) => Some(record.get(index).unwrap_or_default()),
            Values::Cells(cells) => cells.get(index)?.as_deref(),
        }
    }

    /// Where an error is, in words.
    pub fn place(&self, format: Format) -> String {
        let unit = match format {
            Format::Csv => "line",
            Format::Workbook => "row",
            Format::Json | Format::Parquet => "record",
        };
        format!("{unit} {}", self.number)
    }
}

/// Calls `visit` with each row until it returns `false`.
pub(super) fn read(
    path: &Path,
    options: Options,
    mut visit: impl FnMut(&Record<'_>) -> Result<bool, DbError>,
) -> Result<(), DbError> {
    match Format::of(path) {
        Format::Csv => {
            let mut reader = csv_reader(path, options.delimiter)?;
            let offset = reader.get_ref().line_offset();
            let mut record = csv::StringRecord::new();
            while reader
                .read_record(&mut record)
                .map_err(|error| read_error(error, offset))?
            {
                let record = Record {
                    values: Values::Csv(&record),
                    number: record.position().map_or(0, csv::Position::line) + offset,
                    bytes: Some(reader.get_ref().progress(reader.position().byte())),
                };
                if !visit(&record)? {
                    break;
                }
            }
        }
        Format::Workbook => {
            let mut workbook = open_workbook_auto(path).map_err(unreadable)?;
            let names = sheet_names(&workbook);
            let name = names
                .get(options.sheet)
                .ok_or_else(|| DbError::Import("the workbook does not have that sheet any more".into()))?;
            // shortcut: a sheet is read whole into memory, worth streaming if
            // files near Excel's limit of a million rows use too much of it.
            let range = workbook.worksheet_range(name).map_err(unreadable)?;
            let first = range.start().map_or(0, |(row, _)| u64::from(row));
            for (index, row) in range.rows().enumerate() {
                let cells: Vec<_> = row.iter().map(cell).collect();
                // Blank lines are skipped in CSV files too.
                if cells.iter().all(Option::is_none) {
                    continue;
                }
                let record = Record {
                    values: Values::Cells(&cells),
                    number: first + index as u64 + 1,
                    bytes: None,
                };
                if !visit(&record)? {
                    break;
                }
            }
        }
        Format::Json | Format::Parquet => {
            let (db, relation) = open_data(path)?;
            let columns: Vec<String> = described(&db, &relation)?
                .iter()
                .map(|(name, data_type)| as_text(name, data_type))
                .collect();
            let mut statement = db.prepare(&format!("SELECT {} FROM {relation}", columns.join(", ")))?;
            let mut number = 0;
            let mut cells = Vec::with_capacity(columns.len());
            for batch in statement.stream_arrow([])? {
                let batch = batch?;
                let texts = batch
                    .columns()
                    .iter()
                    .map(|column| column.as_string_opt::<i32>())
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| DbError::Internal("DuckDB did not return text".into()))?;
                for row in 0..batch.num_rows() {
                    number += 1;
                    cells.clear();
                    cells.extend(
                        texts
                            .iter()
                            .map(|column| column.is_valid(row).then(|| column.value(row).to_owned())),
                    );
                    let record = Record {
                        values: Values::Cells(&cells),
                        number,
                        bytes: None,
                    };
                    if !visit(&record)? {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}

/// The worksheets of a workbook, without charts and macros.
pub(super) fn sheets(path: &Path) -> Result<Vec<String>, DbError> {
    Ok(sheet_names(&open_workbook_auto(path).map_err(unreadable)?))
}

fn sheet_names(workbook: &calamine::Sheets<std::io::BufReader<std::fs::File>>) -> Vec<String> {
    workbook
        .sheets_metadata()
        .iter()
        .filter(|sheet| sheet.typ == SheetType::WorkSheet)
        .map(|sheet| sheet.name.clone())
        .collect()
}

fn unreadable(error: calamine::Error) -> DbError {
    DbError::Import(format!("the workbook cannot be read: {error}"))
}

/// A cell as the text a CSV file would have, with ISO dates.
fn cell(cell: &Data) -> Option<String> {
    Some(match cell {
        Data::Empty => return None,
        Data::String(text) | Data::DateTimeIso(text) | Data::DurationIso(text) => text.clone(),
        Data::Int(number) => number.to_string(),
        Data::Float(number) => number.to_string(),
        Data::Bool(value) => value.to_string(),
        Data::Error(error) => error.to_string(),
        Data::DateTime(moment) => {
            let days = moment.as_f64();
            if moment.is_duration() || (0.0..1.0).contains(&days) {
                let seconds = (days * 86_400.0).round() as i64;
                let sign = if seconds < 0 { "-" } else { "" };
                let seconds = seconds.abs();
                return Some(format!(
                    "{sign}{:02}:{:02}:{:02}",
                    seconds / 3_600,
                    seconds / 60 % 60,
                    seconds % 60
                ));
            }
            let (year, month, day, hour, minute, second, milli) = moment.to_ymd_hms_milli();
            let date = format!("{year:04}-{month:02}-{day:02}");
            match (hour, minute, second, milli) {
                (0, 0, 0, 0) => date,
                (_, _, _, 0) => format!("{date} {hour:02}:{minute:02}:{second:02}"),
                _ => format!("{date} {hour:02}:{minute:02}:{second:02}.{milli:03}"),
            }
        }
    })
}

/// Column names and types of a JSON or Parquet file.
pub(super) fn data_columns(path: &Path) -> Result<Vec<(String, ColumnType)>, DbError> {
    let (db, relation) = open_data(path)?;
    let columns = described(&db, &relation)?;
    Ok(columns
        .into_iter()
        .map(|(name, data_type)| {
            let kind = if nested(&data_type) {
                ColumnType::Text
            } else {
                ColumnType::for_sql_type(Some(DriverKind::DuckDb), &data_type)
            };
            (name, kind)
        })
        .collect())
}

/// A private DuckDB and the table function that reads `path` in it.
fn open_data(path: &Path) -> Result<(Connection, String), DbError> {
    let file = local_literal(path).map_err(DbError::Import)?;
    let relation = match Format::of(path) {
        Format::Parquet => format!("read_parquet({file})"),
        // Reads every record to find the columns: some appear only in later ones.
        _ => format!("read_json_auto({file}, sample_size = -1)"),
    };
    let config = Config::default().enable_autoload_extension(false)?;
    Ok((Connection::open_in_memory_with_flags(config)?, relation))
}

fn described(db: &Connection, relation: &str) -> Result<Vec<(String, String)>, DbError> {
    let mut statement = db.prepare(&format!("DESCRIBE SELECT * FROM {relation}"))?;
    let columns = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(columns.collect::<duckdb::Result<_>>()?)
}

fn nested(data_type: &str) -> bool {
    data_type.ends_with(']')
        || ["STRUCT(", "MAP(", "UNION("]
            .iter()
            .any(|kind| data_type.starts_with(kind))
}

/// The expression that gives a column as text: JSON for lists and objects,
/// and UTC for times with a zone, which not every engine accepts.
fn as_text(name: &str, data_type: &str) -> String {
    let column = quote_identifier(name);
    if nested(data_type) {
        format!("CASE WHEN {column} IS NOT NULL THEN to_json({column})::VARCHAR END")
    } else if data_type == "JSON" {
        format!("{column} ->> '$'")
    } else if data_type == "TIMESTAMP WITH TIME ZONE" {
        format!("{column}::TIMESTAMP::VARCHAR")
    } else {
        format!("{column}::VARCHAR")
    }
}

/// `path` as a SQL literal for DuckDB's file readers. DuckDB expands wildcards
/// even inside literals, so only a path that names one local file is accepted.
pub fn local_literal(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("Choose a file with a UTF-8 path.")?;
    if path.contains(['*', '?', '[', '\0'])
        || path.contains("://")
        || path.starts_with(r"\\")
        || path.starts_with("//")
    {
        return Err("Choose a local file without wildcard characters in its path.".into());
    }
    Ok(format!("'{}'", path.replace('\'', "''")))
}
