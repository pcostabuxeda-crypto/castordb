//! Parquet export. Each batch of rows becomes an Arrow record batch; the
//! writer flushes a row group every `ROW_GROUP_ROWS` rows, so memory stays
//! bounded however many rows are written.

use std::fs::File;
use std::io::BufWriter;
use std::sync::Arc;

use arrow_array::builder::{BinaryBuilder, BooleanBuilder, Float64Builder, Int64Builder, StringBuilder};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

use crate::error::DbError;
use crate::types::{ColumnMeta, Row, Value};

const ROW_GROUP_ROWS: usize = 64 * 1024;
const NULL: &Value = &Value::Null;

/// Parquet type of one column, fixed by the first rows that have values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
    Float,
    Text,
    Bytes,
}

impl Kind {
    fn of(value: &Value) -> Option<Self> {
        Some(match value {
            Value::Null => return None,
            Value::Bool(_) => Self::Bool,
            Value::Int(_) => Self::Int,
            Value::Float(_) => Self::Float,
            Value::Text(_) => Self::Text,
            Value::Bytes(_) => Self::Bytes,
        })
    }

    /// The column's type when its first rows are all NULL, from the driver's type name.
    fn from_type_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "bool" | "boolean" => Self::Bool,
            "int" | "integer" | "int2" | "int4" | "int8" | "smallint" | "bigint" | "tinyint"
            | "mediumint" => Self::Int,
            "real" | "float" | "float4" | "float8" | "double" | "double precision" => Self::Float,
            "blob" | "bytea" | "binary" | "varbinary" | "longblob" | "image" => Self::Bytes,
            _ => Self::Text,
        }
    }

    /// The column's type from its first values: integers and floats widen to
    /// floats, and any other mix becomes text.
    fn infer(values: impl Iterator<Item = Self>) -> Option<Self> {
        values.reduce(|seen, next| match (seen, next) {
            (a, b) if a == b => a,
            (Self::Int, Self::Float) | (Self::Float, Self::Int) => Self::Float,
            _ => Self::Text,
        })
    }

    fn data_type(self) -> DataType {
        match self {
            Self::Bool => DataType::Boolean,
            Self::Int => DataType::Int64,
            Self::Float => DataType::Float64,
            Self::Text => DataType::Utf8,
            Self::Bytes => DataType::Binary,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Bool => "booleans",
            Self::Int => "integers",
            Self::Float => "floats",
            Self::Text => "text",
            Self::Bytes => "binary data",
        }
    }
}

pub(super) struct Writer {
    columns: Vec<ColumnMeta>,
    names: Vec<String>,
    /// Set by the first rows: the file schema cannot change afterwards.
    started: Option<(ArrowWriter<BufWriter<File>>, SchemaRef, Vec<Kind>)>,
    out: Option<BufWriter<File>>,
}

impl Writer {
    pub(super) fn new(out: BufWriter<File>, columns: &[ColumnMeta]) -> Self {
        Self {
            columns: columns.to_vec(),
            names: super::unique_names(columns),
            started: None,
            out: Some(out),
        }
    }

    pub(super) fn rows(&mut self, rows: &[Row]) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        if self.started.is_none() {
            self.start(rows)?;
        }
        let Some((writer, schema, kinds)) = self.started.as_mut() else {
            return Err(DbError::Internal("Parquet writer not started".into()));
        };
        let arrays = kinds
            .iter()
            .enumerate()
            .map(|(col, kind)| {
                column_array(
                    *kind,
                    &self.names[col],
                    rows.iter().map(|row| row.get(col).unwrap_or(NULL)),
                )
            })
            .collect::<Result<Vec<ArrayRef>, DbError>>()?;
        let batch = RecordBatch::try_new(Arc::clone(schema), arrays).map_err(export_error)?;
        writer.write(&batch).map_err(export_error)
    }

    /// Fixes the schema from `rows`, the first rows of the result.
    fn start(&mut self, rows: &[Row]) -> Result<(), DbError> {
        let kinds: Vec<Kind> = self
            .columns
            .iter()
            .enumerate()
            .map(|(col, column)| {
                Kind::infer(rows.iter().filter_map(|row| row.get(col).and_then(Kind::of)))
                    .unwrap_or_else(|| Kind::from_type_name(&column.type_name))
            })
            .collect();
        let schema = Schema::new(
            self.names
                .iter()
                .zip(&kinds)
                .map(|(name, kind)| Field::new(name, kind.data_type(), true))
                .collect::<Vec<_>>(),
        );
        let out = self
            .out
            .take()
            .ok_or_else(|| DbError::Internal("Parquet writer started twice".into()))?;
        let properties = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .set_max_row_group_row_count(Some(ROW_GROUP_ROWS))
            .build();
        let schema = Arc::new(schema);
        let writer =
            ArrowWriter::try_new(out, Arc::clone(&schema), Some(properties)).map_err(export_error)?;
        self.started = Some((writer, schema, kinds));
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<(), DbError> {
        if self.started.is_none() {
            // No rows: the schema comes from the type names alone.
            self.start(&[])?;
        }
        if let Some((writer, ..)) = self.started {
            writer.close().map_err(export_error)?;
        }
        Ok(())
    }
}

fn column_array<'a>(
    kind: Kind,
    name: &str,
    values: impl Iterator<Item = &'a Value>,
) -> Result<ArrayRef, DbError> {
    let mismatch = |value: &Value| {
        DbError::Export(format!(
            "column \"{name}\" holds {} in its first rows and {} later; Parquet needs one type per column, so export it as CSV or JSON",
            kind.label(),
            Kind::of(value).map_or("NULL", Kind::label),
        ))
    };
    Ok(match kind {
        Kind::Bool => {
            let mut builder = BooleanBuilder::new();
            for value in values {
                match value {
                    Value::Null => builder.append_null(),
                    Value::Bool(b) => builder.append_value(*b),
                    other => return Err(mismatch(other)),
                }
            }
            Arc::new(builder.finish())
        }
        Kind::Int => {
            let mut builder = Int64Builder::new();
            for value in values {
                match value {
                    Value::Null => builder.append_null(),
                    Value::Int(i) => builder.append_value(*i),
                    other => return Err(mismatch(other)),
                }
            }
            Arc::new(builder.finish())
        }
        Kind::Float => {
            let mut builder = Float64Builder::new();
            for value in values {
                match value {
                    Value::Null => builder.append_null(),
                    Value::Float(f) => builder.append_value(*f),
                    Value::Int(i) => builder.append_value(*i as f64),
                    other => return Err(mismatch(other)),
                }
            }
            Arc::new(builder.finish())
        }
        Kind::Text => {
            let mut builder = StringBuilder::new();
            for value in values {
                match value {
                    Value::Null => builder.append_null(),
                    other => builder.append_value(other.to_text()),
                }
            }
            Arc::new(builder.finish())
        }
        Kind::Bytes => {
            let mut builder = BinaryBuilder::new();
            for value in values {
                match value {
                    Value::Null => builder.append_null(),
                    Value::Bytes(bytes) => builder.append_value(bytes),
                    other => return Err(mismatch(other)),
                }
            }
            Arc::new(builder.finish())
        }
    })
}

fn export_error(error: impl std::fmt::Display) -> DbError {
    DbError::Export(format!("Parquet export: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_types_come_from_the_first_values_or_the_type_name() {
        let infer = |values: &[Value]| Kind::infer(values.iter().filter_map(Kind::of));
        assert_eq!(infer(&[Value::Null, Value::Int(1)]), Some(Kind::Int));
        assert_eq!(infer(&[Value::Int(1), Value::Float(0.5)]), Some(Kind::Float));
        assert_eq!(infer(&[Value::Int(1), Value::Text("a".into())]), Some(Kind::Text));
        assert_eq!(infer(&[Value::Null]), None);
        assert_eq!(Kind::from_type_name("BIGINT"), Kind::Int);
        assert_eq!(Kind::from_type_name("interval"), Kind::Text);
        assert_eq!(Kind::from_type_name(""), Kind::Text);
    }
}
