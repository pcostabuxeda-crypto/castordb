//! End-to-end CSV import into SQLite: new and existing tables, column
//! mapping, rollback on bad data, cancellation and the engine messages.
//! The PostgreSQL counterpart lives in `postgres.rs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use castordb_core::engine::{self, Event, Request};
use castordb_core::import::{self, ColumnType, ImportColumn, ImportPlan};
use castordb_core::{connect, ConnectionConfig, DatabaseDriver, DbError, QueryOptions, TableRef, Value};
use tokio_util::sync::CancellationToken;

const ROWS: usize = 1234;

struct Fixture {
    _dir: tempfile::TempDir,
    db: PathBuf,
    csv: PathBuf,
    driver: Arc<dyn DatabaseDriver>,
}

/// An empty database and a `people.csv` with a header and ROWS rows.
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = dir.path().join("import.db");
    std::fs::File::create(&db).expect("create db");
    let mut csv = String::from("id,name,score,active,born\n");
    for n in 1..=ROWS {
        let born = if n % 10 == 0 {
            String::new()
        } else {
            format!("2000-01-{:02}", n % 28 + 1)
        };
        csv.push_str(&format!("{n},\"person {n}, jr\",{}.5,{},{born}\n", n, n % 2 == 0));
    }
    let csv_path = dir.path().join("people.csv");
    std::fs::write(&csv_path, csv).expect("write csv");
    let driver = connect(&ConnectionConfig::Sqlite { path: db.clone() })
        .await
        .expect("connect");
    Fixture {
        _dir: dir,
        db,
        csv: csv_path,
        driver,
    }
}

fn table(name: &str) -> TableRef {
    TableRef {
        schema: None,
        name: name.into(),
    }
}

/// Every column of the preview, as detected.
fn plan_from_preview(csv: &Path, target: &str) -> ImportPlan {
    let preview = import::preview(csv, None).expect("preview");
    ImportPlan {
        path: csv.to_path_buf(),
        delimiter: preview.delimiter,
        has_header: preview.has_header,
        table: table(target),
        create: true,
        columns: preview
            .headers
            .iter()
            .zip(&preview.types)
            .enumerate()
            .map(|(source, (name, kind))| ImportColumn {
                source,
                name: name.clone(),
                kind: *kind,
            })
            .collect(),
    }
}

async fn query(driver: &Arc<dyn DatabaseDriver>, sql: &str) -> Result<Vec<Vec<Value>>, DbError> {
    let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(5000));
    let mut rows = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        rows.extend(page.rows);
    }
    Ok(rows)
}

#[tokio::test]
async fn imports_into_a_new_table_with_detected_types() {
    let fx = fixture().await;
    let plan = plan_from_preview(&fx.csv, "people");
    use ColumnType::*;
    assert_eq!(
        plan.columns.iter().map(|column| column.kind).collect::<Vec<_>>(),
        [Integer, Text, Decimal, Boolean, Date]
    );
    let seen = Arc::new(AtomicU64::new(0));
    let last = Arc::clone(&seen);
    let rows = import::import_csv(
        Arc::clone(&fx.driver),
        plan,
        CancellationToken::new(),
        move |progress| {
            assert!(progress.bytes <= progress.total_bytes);
            last.store(progress.rows, Ordering::Relaxed);
        },
    )
    .await
    .expect("import");
    assert_eq!(rows, ROWS as u64);
    assert_eq!(seen.load(Ordering::Relaxed), ROWS as u64);

    let check = query(
        &fx.driver,
        "SELECT COUNT(*), SUM(active), COUNT(born), typeof(id), typeof(score), typeof(active) FROM people",
    )
    .await
    .expect("check");
    assert_eq!(
        check[0],
        [
            Value::Int(ROWS as i64),
            Value::Int(ROWS as i64 / 2),
            Value::Int((ROWS - ROWS / 10) as i64),
            Value::Text("integer".into()),
            Value::Text("real".into()),
            Value::Text("integer".into()),
        ]
    );
    let first = query(&fx.driver, "SELECT name, born FROM people WHERE id = 1")
        .await
        .expect("first");
    assert_eq!(
        first[0],
        [
            Value::Text("person 1, jr".into()),
            Value::Text("2000-01-02".into())
        ]
    );
}

#[tokio::test]
async fn maps_columns_into_an_existing_table() {
    let fx = fixture().await;
    query(
        &fx.driver,
        "CREATE TABLE members (member_id INTEGER, label TEXT, note TEXT DEFAULT 'kept')",
    )
    .await
    .expect("create");
    let mut plan = plan_from_preview(&fx.csv, "members");
    plan.create = false;
    plan.columns = vec![
        ImportColumn {
            source: 1,
            name: "label".into(),
            kind: ColumnType::Text,
        },
        ImportColumn {
            source: 0,
            name: "member_id".into(),
            kind: ColumnType::Integer,
        },
    ];
    let rows = import::import_csv(Arc::clone(&fx.driver), plan, CancellationToken::new(), |_| {})
        .await
        .expect("import");
    assert_eq!(rows, ROWS as u64);
    let last = query(
        &fx.driver,
        "SELECT member_id, label, note FROM members ORDER BY member_id DESC LIMIT 1",
    )
    .await
    .expect("check");
    assert_eq!(
        last[0],
        [
            Value::Int(ROWS as i64),
            Value::Text(format!("person {ROWS}, jr")),
            Value::Text("kept".into())
        ]
    );
}

#[tokio::test]
async fn a_bad_value_rolls_back_the_table_and_every_row() {
    let fx = fixture().await;
    let text = std::fs::read_to_string(&fx.csv).expect("read") + "9999,late,not a number,true,\n";
    std::fs::write(&fx.csv, text).expect("write");
    let plan = plan_from_preview(&fx.csv, "people");
    let error = import::import_csv(Arc::clone(&fx.driver), plan, CancellationToken::new(), |_| {})
        .await
        .expect_err("bad value");
    let message = error.to_string();
    assert!(message.contains(&format!("line {}", ROWS + 2)), "{message}");
    assert!(message.contains("\"score\""), "{message}");
    // The CREATE TABLE was rolled back with the rows.
    let tables = fx.driver.list_tables().await.expect("tables");
    assert!(tables.is_empty(), "{tables:?}");
}

#[tokio::test]
async fn a_cancelled_import_leaves_nothing_behind() {
    let fx = fixture().await;
    let plan = plan_from_preview(&fx.csv, "people");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = import::import_csv(Arc::clone(&fx.driver), plan, cancel, |_| {}).await;
    assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
    assert!(fx.driver.list_tables().await.expect("tables").is_empty());
}

#[tokio::test]
async fn the_engine_reports_progress_and_the_result() {
    let fx = fixture().await;
    let (handle, mut events) = engine::spawn(500);
    async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Event {
        tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("event in time")
            .expect("engine alive")
    }
    handle
        .send(Request::Connect(ConnectionConfig::Sqlite { path: fx.db.clone() }))
        .expect("send");
    assert!(matches!(next(&mut events).await, Event::Connected { .. }));

    let plan = plan_from_preview(&fx.csv, "people");
    handle.send(Request::Import { id: 7, plan }).expect("send");
    let mut progressed = false;
    loop {
        match next(&mut events).await {
            Event::ImportProgress { id: 7, .. } => progressed = true,
            Event::ImportFinished { id: 7, table, rows } => {
                assert_eq!((table.name.as_str(), rows), ("people", ROWS as u64));
                break;
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert!(progressed);
}
