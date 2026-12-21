//! Excel export. Worksheets use rust_xlsxwriter's constant memory mode, which
//! moves each finished row to a temporary file, so memory stays flat however
//! many rows are written.

use std::fs::File;
use std::io::BufWriter;

use rust_xlsxwriter::{Color, Format, FormatBorder, Workbook, Worksheet, XlsxError};

use crate::error::DbError;
use crate::types::{ColumnMeta, Row, Value};

/// Data rows per worksheet: Excel's 1,048,576 rows minus the header row.
pub(super) const MAX_DATA_ROWS: u32 = 1_048_575;
/// Excel's column limit.
const MAX_COLUMNS: usize = 16_384;
/// Excel's limit for one cell, in UTF-16 code units.
const MAX_CELL_CHARS: usize = 32_767;
/// Integers beyond ±2^53 lose digits as Excel numbers, so they stay text.
const MAX_EXACT_INT: u64 = 1 << 53;

pub(super) struct Writer {
    out: BufWriter<File>,
    workbook: Workbook,
    headers: Vec<String>,
    header: Format,
    /// Shows text as typed, so `=HYPERLINK(...)` from the database never
    /// becomes a formula, even when the user edits the cell.
    literal: Format,
    max_rows: u32,
    /// Index of the worksheet being written and its data rows so far.
    sheet: usize,
    sheet_rows: u32,
    truncated: u64,
}

impl Writer {
    pub(super) fn new(out: BufWriter<File>, columns: &[ColumnMeta], max_rows: u32) -> Result<Self, DbError> {
        if columns.len() > MAX_COLUMNS {
            return Err(DbError::Export(format!(
                "Excel holds at most {MAX_COLUMNS} columns and this result has {}; export it as CSV or Parquet",
                columns.len()
            )));
        }
        let mut writer = Self {
            out,
            workbook: Workbook::new(),
            headers: columns.iter().map(|column| column.name.clone()).collect(),
            header: Format::new()
                .set_bold()
                .set_background_color(Color::RGB(0xD9_EA_E6))
                .set_border_bottom(FormatBorder::Thin),
            literal: Format::new().set_quote_prefix(),
            max_rows,
            sheet: 0,
            sheet_rows: 0,
            truncated: 0,
        };
        writer.add_sheet()?;
        Ok(writer)
    }

    fn add_sheet(&mut self) -> Result<(), DbError> {
        let number = self.workbook.worksheets().len() + 1;
        let sheet = self
            .workbook
            .add_worksheet_with_constant_memory()
            .map_err(export_error)?;
        sheet
            .set_name(if number == 1 {
                "Results".to_owned()
            } else {
                format!("Results {number}")
            })
            .map_err(export_error)?;
        for (col, name) in self.headers.iter().enumerate() {
            let col = col as u16;
            let (name, _) = fit_cell(name);
            sheet
                .write_string_with_format(0, col, name, &self.header)
                .map_err(export_error)?;
            // Header width as a cheap stand-in for autofit, which would need every row in memory.
            let width = name.chars().count().clamp(10, 50) as f64 + 2.0;
            sheet.set_column_width(col, width).map_err(export_error)?;
        }
        if !self.headers.is_empty() {
            sheet.set_freeze_panes(1, 0).map_err(export_error)?;
        }
        self.sheet = number - 1;
        self.sheet_rows = 0;
        Ok(())
    }

    /// Filters the header and data rows of the current sheet; called once it is full or last.
    fn close_sheet(&mut self) -> Result<(), DbError> {
        let Some(last_col) = self.headers.len().checked_sub(1) else {
            return Ok(());
        };
        let rows = self.sheet_rows;
        self.current()?
            .autofilter(0, 0, rows, last_col as u16)
            .map_err(export_error)?;
        Ok(())
    }

    fn current(&mut self) -> Result<&mut Worksheet, DbError> {
        self.workbook
            .worksheet_from_index(self.sheet)
            .map_err(export_error)
    }

    pub(super) fn rows(&mut self, rows: &[Row]) -> Result<(), DbError> {
        for row in rows {
            if self.sheet_rows == self.max_rows {
                self.close_sheet()?;
                self.add_sheet()?;
            }
            self.sheet_rows += 1;
            let line = self.sheet_rows;
            let literal = self.literal.clone();
            let mut truncated = 0;
            let sheet = self.current()?;
            for (col, value) in row.iter().enumerate() {
                truncated += write_value(sheet, line, col as u16, value, &literal).map_err(export_error)?;
            }
            self.truncated += truncated;
        }
        Ok(())
    }

    /// Writes the workbook and returns how many cells were cut to Excel's limit.
    pub(super) fn finish(mut self) -> Result<u64, DbError> {
        self.close_sheet()?;
        self.workbook
            .save_to_writer(&mut self.out)
            .map_err(export_error)?;
        std::io::Write::flush(&mut self.out)?;
        Ok(self.truncated)
    }
}

/// Writes one cell and returns 1 if its text had to be cut. NULL stays an empty cell.
fn write_value(
    sheet: &mut Worksheet,
    row: u32,
    col: u16,
    value: &Value,
    literal: &Format,
) -> Result<u64, XlsxError> {
    match value {
        Value::Null => {}
        Value::Bool(b) => {
            sheet.write_boolean(row, col, *b)?;
        }
        Value::Int(i) if i.unsigned_abs() <= MAX_EXACT_INT => {
            sheet.write_number(row, col, *i as f64)?;
        }
        Value::Float(f) if f.is_finite() => {
            sheet.write_number(row, col, *f)?;
        }
        other => {
            let text = other.to_text();
            let (text, cut) = fit_cell(&text);
            if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
                sheet.write_string_with_format(row, col, text, literal)?;
            } else {
                sheet.write_string(row, col, text)?;
            }
            return Ok(u64::from(cut));
        }
    }
    Ok(0)
}

/// `text` cut at a character boundary to Excel's cell limit, and whether it was cut.
fn fit_cell(text: &str) -> (&str, bool) {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        units += c.len_utf16();
        if units > MAX_CELL_CHARS {
            return (&text[..index], true);
        }
    }
    (text, false)
}

fn export_error(error: XlsxError) -> DbError {
    DbError::Export(format!("Excel export: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        let short = "Café";
        assert_eq!(fit_cell(short), (short, false));
        // Each emoji takes two UTF-16 units, so the cut lands between two of them.
        let long = "😀".repeat(MAX_CELL_CHARS);
        let (cut, truncated) = fit_cell(&long);
        assert!(truncated);
        assert_eq!(cut.chars().count(), MAX_CELL_CHARS / 2);
    }
}
