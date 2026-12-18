//! CSV export that streams rows to disk instead of collecting them in RAM.

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex};

use crate::error::DbError;
use crate::query::QueryCursor;
use crate::types::{ColumnMeta, Row};

/// Outcome of a successful export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSummary {
    pub rows_written: u64,
    /// `true` when the cursor was read to the end, i.e. the file holds the
    /// complete result and the cursor has no more pages to offer.
    pub cursor_drained: bool,
}

/// Writes `columns` + `loaded` rows, then every page still pending in
/// `cursor` (if any), to a CSV file at `path`.
///
/// File I/O runs on a blocking thread fed through a small channel, so at most
/// a couple of pages are in memory at any time.
pub async fn export_csv(
    path: PathBuf,
    columns: Arc<[ColumnMeta]>,
    loaded: Arc<Vec<Row>>,
    cursor: Option<Arc<Mutex<QueryCursor>>>,
) -> Result<ExportSummary, DbError> {
    let (tx, mut rx) = mpsc::channel::<Vec<Row>>(2);

    let writer = tokio::task::spawn_blocking(move || -> Result<u64, DbError> {
        let mut csv = csv::Writer::from_writer(BufWriter::new(File::create(&path)?));
        csv.write_record(columns.iter().map(|column| column.name.as_str()))?;
        let mut written: u64 = 0;
        for row in loaded.iter() {
            write_row(&mut csv, row)?;
            written += 1;
        }
        while let Some(rows) = rx.blocking_recv() {
            for row in &rows {
                write_row(&mut csv, row)?;
                written += 1;
            }
        }
        csv.flush()?;
        Ok(written)
    });

    let mut cursor_drained = cursor.is_none();
    if let Some(cursor) = cursor {
        let mut cursor = cursor.lock().await;
        loop {
            match cursor.next_page().await? {
                Some(page) => {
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
                None => {
                    cursor_drained = true;
                    break;
                }
            }
        }
    }
    drop(tx);

    let rows_written = writer
        .await
        .map_err(|error| DbError::Internal(format!("CSV writer task failed: {error}")))??;
    Ok(ExportSummary {
        rows_written,
        cursor_drained,
    })
}

fn write_row<W: std::io::Write>(csv: &mut csv::Writer<W>, row: &Row) -> Result<(), DbError> {
    for value in row {
        csv.write_field(value.to_text().as_bytes())?;
    }
    // Terminates the record started by the `write_field` calls above.
    csv.write_record(None::<&[u8]>)?;
    Ok(())
}
