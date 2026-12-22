//! End-to-end CSV import: new and existing tables, column mapping, rollback
//! on bad data, cancellation and the engine messages. The cases at the end
//! run on SQLite and, when `CASTORDB_PG_URL` is set, on PostgreSQL too.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use castordb_core::engine::{self, Event, Request};
use castordb_core::import::{self, ColumnType, ImportColumn, ImportPlan};
use castordb_core::{
    connect, ConnectionConfig, DatabaseDriver, DbError, PostgresConfig, QueryOptions, TableRef, Value,
};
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
async fn imports_unicode_spreadsheets_across_buffers_and_batches() {
    let fx = fixture().await;
    let mut text = String::from("\u{feff}sep=;\r\nid;note\r\n1;\"");
    // Put the two halves of the emoji on opposite sides of the 8 KiB input buffer.
    let note = format!(
        "{}🦫; Júlia\r\n東京",
        "x".repeat(4095 - text.encode_utf16().count())
    );
    text.push_str(&note);
    text.push_str("\"\r\n");
    for n in 2..=ROWS {
        text.push_str(&format!("{n};漢字東京\r\n"));
    }
    let bytes = text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
    let size = bytes.len() as u64;
    std::fs::write(&fx.csv, bytes).expect("write");
    let plan = plan_from_preview(&fx.csv, "notes");
    assert_eq!(plan.delimiter, b';');
    let seen = Arc::new(AtomicU64::new(0));
    let last = Arc::clone(&seen);
    let rows = import::import_csv(
        Arc::clone(&fx.driver),
        plan,
        CancellationToken::new(),
        move |progress| {
            assert_eq!(progress.total_bytes, size);
            assert!(progress.bytes <= size);
            assert!(last.swap(progress.bytes, Ordering::Relaxed) <= progress.bytes);
        },
    )
    .await
    .expect("import");
    assert_eq!(rows, ROWS as u64);
    assert_eq!(seen.load(Ordering::Relaxed), size);
    let data = query(&fx.driver, "SELECT note FROM notes ORDER BY id")
        .await
        .expect("read");
    assert_eq!(data[0], [Value::Text(note)]);
    assert_eq!(data[ROWS - 1], [Value::Text("漢字東京".into())]);
}

#[tokio::test]
async fn late_utf16_error_rolls_back_earlier_batches() {
    let fx = fixture().await;
    let original = std::fs::read_to_string(&fx.csv).expect("read");
    let mut bytes = format!("\u{feff}{original}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    bytes.push(0x41);
    std::fs::write(&fx.csv, bytes).expect("write");
    let plan = plan_from_preview(&fx.csv, "people");
    let error = import::import_csv(Arc::clone(&fx.driver), plan, CancellationToken::new(), |_| {})
        .await
        .expect_err("truncated character");
    assert!(error.to_string().contains("invalid UTF-16"), "{error}");
    assert!(fx.driver.list_tables().await.expect("tables").is_empty());
}

#[tokio::test]
async fn separator_does_not_hide_the_first_data_row_or_shift_error_lines() {
    let fx = fixture().await;
    std::fs::write(&fx.csv, "sep=|\n1|first\n2|second\n").expect("write");
    let plan = plan_from_preview(&fx.csv, "people");
    assert!(!plan.has_header);
    std::fs::write(&fx.csv, "sep=|\n1|first\nbad|second\n").expect("write");
    let error = import::import_csv(Arc::clone(&fx.driver), plan, CancellationToken::new(), |_| {})
        .await
        .expect_err("not an integer");
    assert!(error.to_string().contains("line 3,"), "{error}");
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

// --- Cases shared by SQLite and PostgreSQL -------------------------------

/// Accents, emoji, quotes in names and values, line breaks inside fields,
/// `\.` (COPY's end-of-data marker), a BOM, CRLF line ends, a blank line and
/// empty values. Text keeps empty strings; other types turn them into NULL.
const TRICKY_CSV: &str = "\u{feff}id,\"Nom \"\"curt\"\"\",ciutat,nota,quantitat,data\r\n\
    1,Àngels Pérez,L'Hospitalet de Llobregat,\"Diu \"\"hola\"\"\",10,2024-01-02\r\n\
    2,\"Joan, el \"\"Gran\"\"\",Girona,\"línia 1\r\nlínia 2\nlínia 3\",,\r\n\
    \r\n\
    3,\"\",,\"\",-5,\r\n\
    4,emoji 🦫 i ñ,São Paulo,\"a\n\\.\nb\",0,2024-12-31\r\n\
    5,tab\there,back\\slash,\\.,7,\r\n";

fn tricky_rows() -> Vec<Vec<Value>> {
    let text = |value: &str| Value::Text(value.into());
    vec![
        vec![
            Value::Int(1),
            text("Àngels Pérez"),
            text("L'Hospitalet de Llobregat"),
            text("Diu \"hola\""),
            Value::Int(10),
            text("2024-01-02"),
        ],
        vec![
            Value::Int(2),
            text("Joan, el \"Gran\""),
            text("Girona"),
            text("línia 1\r\nlínia 2\nlínia 3"),
            Value::Null,
            Value::Null,
        ],
        vec![
            Value::Int(3),
            text(""),
            text(""),
            text(""),
            Value::Int(-5),
            Value::Null,
        ],
        vec![
            Value::Int(4),
            text("emoji 🦫 i ñ"),
            text("São Paulo"),
            text("a\n\\.\nb"),
            Value::Int(0),
            text("2024-12-31"),
        ],
        vec![
            Value::Int(5),
            text("tab\there"),
            text("back\\slash"),
            text("\\."),
            Value::Int(7),
            Value::Null,
        ],
    ]
}

/// `name` in the test schema (PostgreSQL) or the main database (SQLite).
fn in_schema(schema: Option<&str>, name: &str) -> TableRef {
    TableRef {
        schema: schema.map(str::to_owned),
        name: name.into(),
    }
}

async fn count(driver: &Arc<dyn DatabaseDriver>, table: &TableRef) -> Value {
    let rows = query(driver, &format!("SELECT COUNT(*) FROM {}", table.sql_name()))
        .await
        .expect("count");
    rows[0][0].clone()
}

async fn tricky_text_round_trips(driver: Arc<dyn DatabaseDriver>, schema: Option<&str>) {
    let dir = tempfile::tempdir().expect("temp dir");
    let csv = dir.path().join("clients.csv");
    std::fs::write(&csv, TRICKY_CSV).expect("write csv");

    let preview = import::preview(&csv, None).expect("preview");
    assert_eq!((preview.delimiter, preview.has_header), (b',', true));
    assert_eq!(
        preview.headers,
        ["id", "Nom \"curt\"", "ciutat", "nota", "quantitat", "data"]
    );
    use ColumnType::*;
    assert_eq!(preview.types, [Integer, Text, Text, Text, Integer, Date]);
    assert_eq!(preview.rows.len(), 5, "the blank line is not a row");

    let mut plan = plan_from_preview(&csv, "clients");
    plan.table = in_schema(schema, "clients");
    let rows = import::import_csv(
        Arc::clone(&driver),
        plan.clone(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("import");
    assert_eq!(rows, 5);
    let saved = query(
        &driver,
        &format!(
            r#"SELECT id, "Nom ""curt""", ciutat, nota, quantitat, CAST(data AS TEXT) FROM {} ORDER BY id"#,
            plan.table.sql_name()
        ),
    )
    .await
    .expect("read back");
    assert_eq!(saved, tricky_rows());
}

const SCORES: usize = 1234;

/// `SCORES` rows; row `bad_row` (1-based) gets `bad_points` if given.
fn scores_csv(dir: &Path, bad: Option<(usize, &str)>) -> PathBuf {
    let mut csv = String::from("id;name;points\n");
    for n in 1..=SCORES {
        let points = match bad {
            Some((row, value)) if row == n => value.to_owned(),
            _ => (n % 1000).to_string(),
        };
        csv.push_str(&format!("{n};\"Núria {n}\";{points}\n"));
    }
    let path = dir.join(format!("scores-{}.csv", bad.map_or(0, |(row, _)| row)));
    std::fs::write(&path, csv).expect("write csv");
    path
}

fn scores_plan(csv: &Path, table: &TableRef) -> ImportPlan {
    let column = |source, name: &str, kind| ImportColumn {
        source,
        name: name.into(),
        kind,
    };
    ImportPlan {
        path: csv.to_path_buf(),
        delimiter: b';',
        has_header: true,
        table: table.clone(),
        create: false,
        columns: vec![
            column(0, "id", ColumnType::Integer),
            column(1, "name", ColumnType::Text),
            column(2, "points", ColumnType::Integer),
        ],
    }
}

/// Batches of 500 rows are already written when row 700 fails, so these
/// show that the transaction, not the reader, keeps them out.
async fn mid_file_failures_import_nothing(driver: Arc<dyn DatabaseDriver>, schema: Option<&str>) {
    let dir = tempfile::tempdir().expect("temp dir");
    let table = in_schema(schema, "scores");
    query(
        &driver,
        &format!(
            "CREATE TABLE {0} (id integer, name text, points integer CHECK (points < 5000)); \
             INSERT INTO {0} VALUES (-1, 'kept', 1), (-2, 'kept', 2), (-3, 'kept', 3);",
            table.sql_name()
        ),
    )
    .await
    .expect("create");
    // `cancel_after`: rows read before the progress callback cancels.
    let import = |csv: PathBuf, cancel_after: Option<u64>| {
        let plan = scores_plan(&csv, &table);
        let driver = Arc::clone(&driver);
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        import::import_csv(driver, plan, cancel, move |progress| {
            if cancel_after.is_some_and(|rows| progress.rows >= rows) {
                stop.cancel();
            }
        })
    };

    // A value the reader cannot convert.
    let error = import(scores_csv(dir.path(), Some((700, "lots"))), None)
        .await
        .expect_err("bad value");
    let message = error.to_string();
    assert!(
        message.contains("line 701") && message.contains("\"points\""),
        "{message}"
    );
    assert_eq!(count(&driver, &table).await, Value::Int(3));

    // A value the database rejects.
    let error = import(scores_csv(dir.path(), Some((700, "9000"))), None)
        .await
        .expect_err("check violation");
    assert!(error.to_string().to_lowercase().contains("check"), "{error}");
    assert_eq!(count(&driver, &table).await, Value::Int(3));

    // Bytes that are not UTF-8 (a Latin-1 "à") in the middle of the file.
    let latin1 = scores_csv(dir.path(), Some((700, "MARK")));
    let bytes = std::fs::read(&latin1).expect("read csv");
    let at = bytes.windows(4).position(|w| w == b"MARK").expect("marker");
    std::fs::write(&latin1, [&bytes[..at], b"\xe0", &bytes[at + 4..]].concat()).expect("write csv");
    let error = import(latin1, None).await.expect_err("bad encoding");
    assert!(error.to_string().starts_with("line 701 is not UTF-8"), "{error}");
    assert_eq!(count(&driver, &table).await, Value::Int(3));

    // Cancelled once the first batch is in (the progress callback cancels).
    let result = import(scores_csv(dir.path(), None), Some(500)).await;
    assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
    assert_eq!(count(&driver, &table).await, Value::Int(3));

    // The pool is still healthy: a clean import goes through.
    let rows = import::import_csv(
        Arc::clone(&driver),
        scores_plan(&scores_csv(dir.path(), None), &table),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("clean import");
    assert_eq!(rows, SCORES as u64);
    assert_eq!(count(&driver, &table).await, Value::Int(3 + SCORES as i64));
}

#[tokio::test]
async fn sqlite_keeps_tricky_text() {
    let fx = fixture().await;
    tricky_text_round_trips(Arc::clone(&fx.driver), None).await;
}

#[tokio::test]
async fn sqlite_mid_file_failures_import_nothing() {
    let fx = fixture().await;
    mid_file_failures_import_nothing(Arc::clone(&fx.driver), None).await;
}

/// A driver on a fresh `schema`, or `None` (test skipped) without a server.
async fn postgres(schema: &str) -> Option<Arc<dyn DatabaseDriver>> {
    let Some(url) = std::env::var("CASTORDB_PG_URL")
        .ok()
        .filter(|url| !url.is_empty())
    else {
        eprintln!("skipped: set CASTORDB_PG_URL to run PostgreSQL tests");
        return None;
    };
    let config = PostgresConfig::from_url(&url).expect("CASTORDB_PG_URL must be a postgres:// URL");
    let driver = connect(&ConnectionConfig::Postgres(config))
        .await
        .expect("connect");
    query(
        &driver,
        &format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema};"),
    )
    .await
    .expect("schema");
    Some(driver)
}

#[tokio::test]
async fn postgres_keeps_tricky_text() {
    if let Some(driver) = postgres("csv_tricky").await {
        tricky_text_round_trips(driver, Some("csv_tricky")).await;
    }
}

#[tokio::test]
async fn postgres_mid_file_failures_import_nothing() {
    if let Some(driver) = postgres("csv_mid_file").await {
        mid_file_failures_import_nothing(driver, Some("csv_mid_file")).await;
    }
}
