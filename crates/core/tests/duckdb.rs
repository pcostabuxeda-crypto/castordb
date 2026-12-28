mod common;
#[path = "common/routines.rs"]
mod routines;
#[path = "common/transaction.rs"]
mod transaction;
#[path = "common/transfer.rs"]
mod transfer;

use castordb_core::{
    connect, driver::connect_with_access, import::ImportBatch, ConnectionConfig, DatabaseDriver, DbError,
    DriverKind, QueryOptions, Row, TableKind, TableRef, Value,
};
use std::path::Path;
const ROWS: i64 = 3;
const FIXTURE: &str = "CREATE TABLE people(id INTEGER PRIMARY KEY, name VARCHAR, age INTEGER);
    INSERT INTO people VALUES (1,'Ada',22),(2,'Ben',33),(3,'Cam',44);";

fn config(path: impl AsRef<Path>) -> ConnectionConfig {
    ConnectionConfig::DuckDb {
        path: path.as_ref().to_owned(),
    }
}
async fn query(db: &dyn DatabaseDriver, sql: &str) -> Result<Vec<Row>, DbError> {
    let mut cursor = db.execute(sql.to_owned(), QueryOptions::new(2));
    let mut rows = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        assert!(page.rows.len() <= 2);
        rows.extend(page.rows);
    }
    Ok(rows)
}

#[tokio::test]
async fn memory_catalog_plans_and_edits() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let db = db.as_ref();
    assert_eq!(db.kind(), DriverKind::DuckDb);
    query(db, FIXTURE).await?;
    query(db, "CREATE VIEW adults AS SELECT * FROM people WHERE age>=18").await?;
    let tables = db.list_tables().await?;
    assert_eq!(tables.len(), 2);
    assert_eq!(tables[0].kind, TableKind::View);
    assert_eq!(db.list_columns(&tables[0].table).await?.len(), 3);
    let columns = db.list_columns(&tables[1].table).await?;
    assert!(columns[0].primary_key);
    assert!(!columns[0].nullable);
    assert_eq!(columns[1].data_type, "VARCHAR");
    assert_eq!(query(db, &tables[1].table.preview_sql()).await?.len(), 3);
    let mut preview = db.execute(tables[1].table.preview_sql(), QueryOptions::new(10));
    let page = preview.next_page().await?.unwrap();
    let mut browse = castordb_core::browse::Browse {
        search: "aDa".into(),
        ..Default::default()
    };
    browse.cycle_sort(0);
    let filtered = browse.sql(&tables[1].table, db.kind(), &page.columns).unwrap();
    assert_eq!(
        query(db, &filtered).await?,
        vec![vec![Value::Int(1), Value::Text("Ada".into()), Value::Int(22)]]
    );
    let plan = db.explain("SELECT * FROM people WHERE age>25").await?;
    assert!(
        plan.iter().any(|s| s.access == castordb_core::plan::Access::Scan),
        "{plan:?}"
    );
    assert!(db.explain("SELECT 1; DELETE FROM people").await.is_err());
    common::exercise_edits(db, Some("main".into())).await;
    query(
        db,
        "CREATE TABLE orders(id INTEGER, customer INTEGER REFERENCES people(id))",
    )
    .await?;
    let schema = db.schema().await?;
    assert_eq!(schema.tables.len(), 2);
    assert_eq!(schema.links.len(), 1);
    common::exercise_references(db, Some("main".into()), Some("main".into())).await
}

#[tokio::test]
async fn file_read_only_and_missing_path() -> Result<(), DbError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.ddb");
    let cfg = config(&path);
    assert!(matches!(connect(&cfg).await, Err(DbError::FileNotFound(_))));
    assert!(!path.exists());
    duckdb::Connection::open(&path)?.execute_batch(FIXTURE)?;
    let db = connect_with_access(&cfg, true).await?;
    common::exercise_read_only(db.as_ref(), Some("main".into())).await?;
    let csv = dir.path().join("actual.csv");
    std::fs::write(&csv, "id\n12\n")?;
    let path = csv.display().to_string().replace('\'', "''");
    assert!(query(db.as_ref(), &format!("SELECT * FROM read_csv('{path}')"))
        .await
        .is_err());
    db.close().await;
    Ok(())
}

#[tokio::test]
async fn native_types_and_streaming() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let sql = "SELECT NULL, true, 123, 1.5::DOUBLE, '922337203685477580812'::HUGEINT,
       1234.560::DECIMAL(14,3), '550e8400-e29b-41d4-a716-446655440000'::UUID, INTERVAL 2 DAY,
       [1,2], {'key':42}, MAP(['a'],[2]), from_hex('ff00'), '340282366920938463463374607431768211455'::UHUGEINT";
    let rows = query(db.as_ref(), sql).await?;
    assert_eq!(
        query(db.as_ref(), "SELECT NULL::VARCHAR, 'NULL'").await?[0],
        vec![Value::Null, Value::Text("NULL".into())]
    );
    let row = &rows[0];
    assert_eq!(
        &row[..4],
        &[Value::Null, Value::Bool(true), Value::Int(123), Value::Float(1.5)]
    );
    assert_eq!(row[4].to_text(), "922337203685477580812");
    assert_eq!(row[5].to_text(), "1234.560");
    assert_eq!(row[6].to_text(), "550e8400-e29b-41d4-a716-446655440000");
    for (cell, part) in row[7..11].iter().zip(["2", "1", "42", "a"]) {
        assert!(cell.to_text().contains(part), "{cell:?}");
    }
    assert_eq!(row[11], Value::Bytes(vec![255, 0]));
    assert_eq!(row[12].to_text(), u128::MAX.to_string());
    let mut cursor = db.execute("SELECT i FROM range(1000000) t(i)".into(), QueryOptions::new(16));
    assert_eq!(cursor.next_page().await?.unwrap().rows.len(), 16);
    cursor.cancel();
    assert!(matches!(cursor.next_page().await, Err(DbError::Cancelled)));
    assert_eq!(query(db.as_ref(), "SELECT 42").await?[0][0], Value::Int(42));
    Ok(())
}

#[tokio::test]
async fn local_formats_are_bundled() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let dir = tempfile::tempdir()?;
    for ext in ["parquet", "csv", "json"] {
        let file = dir.path().join(format!("people.{ext}"));
        let path = file.display().to_string().replace('\'', "''");
        query(
            db.as_ref(),
            &format!("COPY (SELECT 123 AS id) TO '{path}' (FORMAT {ext})"),
        )
        .await?;
        let rows = query(db.as_ref(), &format!("SELECT id FROM '{path}'")).await?;
        assert_eq!(rows[0][0], Value::Int(123));
    }
    Ok(())
}

#[tokio::test]
async fn memory_sessions_are_isolated_and_scripts_keep_their_order() -> Result<(), DbError> {
    let one = connect(&config(":memory:")).await?;
    let two = connect(&config(":memory:")).await?;
    let mut script=one.execute("CREATE TABLE t(id INTEGER); INSERT INTO t VALUES (1),(2); SELECT * FROM t ORDER BY id; SELECT 3; INSERT INTO t VALUES (4)".into(),QueryOptions::new(10));
    let page = script.next_page().await?.unwrap();
    assert_eq!(page.rows, vec![vec![Value::Int(1)], vec![Value::Int(2)]]);
    assert_eq!(script.next_page().await?.unwrap().rows, vec![vec![Value::Int(3)]]);
    assert_eq!(script.next_page().await?.unwrap().rows_affected, Some(3));
    assert_eq!(one.list_tables().await?.len(), 1);
    assert!(two.list_tables().await?.is_empty());
    let mut empty = one.execute("SELECT id FROM t WHERE false".into(), QueryOptions::new(10));
    let page = empty.next_page().await?.unwrap();
    assert!(page.done && page.rows.is_empty());
    assert_eq!(page.columns[0].name, "id");
    one.close().await;
    assert!(matches!(one.list_tables().await, Err(DbError::NotConnected)));
    Ok(())
}

#[tokio::test]
async fn file_writes_persist_and_csv_export_drains_the_cursor() -> Result<(), DbError> {
    use castordb_core::export::{export, ExportFormat};
    use std::sync::Arc;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sales.duckdb");
    duckdb::Connection::open(&path)?.execute_batch("CREATE TABLE sales(id BIGINT, price DECIMAL(17,2))")?;
    let cfg = config(&path);
    let writer = connect(&cfg).await?;
    query(
        writer.as_ref(),
        "INSERT INTO sales SELECT i, i * 0.25 FROM range(4097) t(i)",
    )
    .await?;
    writer.close().await;
    let reader = connect_with_access(&cfg, true).await?;
    let mut cursor = reader.execute(
        "SELECT id,price FROM sales ORDER BY id".into(),
        QueryOptions::new(500),
    );
    let first = cursor.next_page().await?.unwrap();
    assert_eq!(first.rows.len(), 500);
    let csv = dir.path().join("sales.csv");
    let summary = export(
        csv.clone(),
        ExportFormat::Csv,
        first.columns,
        Arc::new(first.rows),
        Some(Arc::new(tokio::sync::Mutex::new(cursor))),
        Default::default(),
        |_| {},
    )
    .await?;
    assert_eq!(summary.rows_written, 4097);
    assert!(summary.cursor_drained);
    assert_eq!(std::fs::read_to_string(csv)?.lines().last(), Some("4096,1024.00"));
    Ok(())
}

#[tokio::test]
async fn csv_batches_are_atomic() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let table = TableRef {
        schema: None,
        name: "order".into(),
    };
    for done in [false, true] {
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(ImportBatch::Rows(vec![vec![Value::Int(42)]]))
            .await
            .unwrap();
        tx.send(if done {
            ImportBatch::Done
        } else {
            ImportBatch::Failed(DbError::Cancelled)
        })
        .await
        .unwrap();
        let result = db
            .import(
                Some("CREATE TABLE \"order\" (id BIGINT)".into()),
                &table,
                &["id".into()],
                rx,
                &Default::default(),
            )
            .await;
        if done {
            assert_eq!(result?, 1);
        } else {
            assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
            assert!(db.list_tables().await?.is_empty());
        }
    }
    assert_eq!(
        query(db.as_ref(), &table.preview_sql()).await?[0][0],
        Value::Int(42)
    );
    Ok(())
}

#[tokio::test]
async fn excel_and_parquet_export_keep_types_unicode_and_nulls() {
    let driver = connect(&config(":memory:")).await.expect("connect");
    common::export_keeps_types(driver.as_ref(), "SELECT 1 AS id, 'Café ☕ 東京' AS name, 2.5::DOUBLE AS score, NULL AS missing, '=1+1' AS formula UNION ALL SELECT 2, 'second', -1.25::DOUBLE, NULL, '@sum' ORDER BY id").await;
}

/// DuckDB's own Parquet reader, a separate implementation, reads back what CastorDB wrote.
#[tokio::test]
async fn parquet_export_reads_back_in_duckdb() -> Result<(), DbError> {
    use castordb_core::export::{export, ExportFormat};
    use std::sync::Arc;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("people.parquet");
    let db = connect(&config(":memory:")).await?;
    let mut cursor = db.execute(
        "SELECT 1 AS id, 'Café ☕' AS name, NULL::INTEGER AS age, 'x'::BLOB AS raw, true AS ok \
         UNION ALL SELECT 2, NULL, 7, NULL, false ORDER BY id"
            .into(),
        QueryOptions::new(1),
    );
    let first = cursor.next_page().await?.ok_or(DbError::NotConnected)?;
    export(
        path.clone(),
        ExportFormat::Parquet,
        first.columns,
        Arc::new(first.rows),
        Some(Arc::new(tokio::sync::Mutex::new(cursor))),
        Default::default(),
        |_| {},
    )
    .await?;
    let sql = format!(
        "SELECT id, name, age, raw, ok, typeof(id), typeof(age), typeof(raw), typeof(ok) FROM read_parquet('{}') ORDER BY id",
        path.display().to_string().replace('\'', "''")
    );
    let rows = query(db.as_ref(), &sql).await?;
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(
        rows[0],
        vec![
            Value::Int(1),
            text("Café ☕"),
            Value::Null,
            Value::Bytes(b"x".to_vec()),
            Value::Bool(true),
            text("BIGINT"),
            text("BIGINT"),
            text("BLOB"),
            text("BOOLEAN"),
        ]
    );
    assert_eq!(
        rows[1][1..5],
        [Value::Null, Value::Int(7), Value::Null, Value::Bool(false)]
    );
    Ok(())
}

#[tokio::test]
async fn query_parameters_keep_their_values() -> Result<(), DbError> {
    common::parameters_keep_values(connect(&config(":memory:")).await?.as_ref()).await;
    Ok(())
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let config = ConnectionConfig::DuckDb {
        path: ":memory:".into(),
    };
    let driver = connect(&config).await?;
    let structure = common::exercise_structure(driver.as_ref(), Some("main".into()), "", None).await?;
    assert!(!structure.rebuilt);
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let columns = "(id HUGEINT, \"na\"\"me\" TEXT, score DOUBLE, price DECIMAL(18,3), raw BLOB, day DATE, stamp TIMESTAMP, \
                   flag BOOLEAN, tags TEXT[], pair STRUCT(a INT, \"b c\" TEXT), who UUID, never DATE, \
                   pairs MAP(TEXT, TIMESTAMP), deep STRUCT(n DOUBLE[], raw BLOB)[], fixed INT[2], \
                   moment TIMESTAMPTZ, moments TIMESTAMPTZ[])";
    common::inserts_rebuild_a_table(
        db.as_ref(),
        &format!(
            "CREATE TABLE source {columns}; CREATE TABLE copy {columns};
             INSERT INTO source VALUES
               (1, 'O''Neil \\ ☕', 0.1, 12345.678, '\\x00\\xFF'::BLOB, '2026-01-02', '2026-01-02 03:04:05.678901', true,
                ['a,b', NULL, '', 'null', ' x', 'it''s \\\"', 'plain'], {{'a': 1, 'b c': 'x: y'}},
                '00000000-0000-0000-0000-000000000001', NULL, MAP {{'k=1': '2026-01-02 03:04:05', 'z': NULL}},
                [{{'n': [0.1, NULL], 'raw': '\\x00a'::BLOB}}, NULL], [1, 2],
                '2026-01-02 03:04:05.678901+02', ['2026-01-02 03:04:05+02', NULL]),
               (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (170141183460469231731687303715884105727, '', '-inf', -1, ''::BLOB, '1970-01-01', '1970-01-01', false, [],
                NULL, NULL, NULL, MAP {{}}, [], NULL, NULL, NULL);"
        ),
        TableRef { schema: None, name: "copy".into() },
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn transactions() {
    transaction::exercise(config(":memory:")).await;
}

#[tokio::test]
async fn a_backup_can_be_run_again() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    common::a_backup_can_be_run_again(
        db.as_ref(),
        &[],
        [
            "CREATE SCHEMA other; CREATE SEQUENCE other.\"my ids\" START 5; CREATE TYPE mood AS ENUM ('sad', 'it''s');
             CREATE TABLE parent (id INT DEFAULT nextval('other.\"my ids\"') PRIMARY KEY, feeling mood,
               twice INT GENERATED ALWAYS AS (id * 2));
             CREATE TABLE a_child (id INT, parent INT REFERENCES parent (id));
             CREATE TABLE other.\"far away\" (day DATE);
             CREATE UNIQUE INDEX one ON a_child (id);
             CREATE VIEW z_view AS SELECT feeling FROM parent; CREATE VIEW a_view AS SELECT * FROM z_view;
             INSERT INTO parent (feeling) SELECT 'it''s' FROM range(1500);
             INSERT INTO a_child VALUES (1, 6); INSERT INTO other.\"far away\" VALUES ('2026-01-02');",
            "DROP VIEW a_view; DROP VIEW z_view; DROP TABLE a_child; DROP TABLE parent; DROP SCHEMA other CASCADE;
             DROP TYPE mood",
            "INSERT INTO parent (feeling) VALUES ('sad')",
        ],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_failed_script_leaves_no_transaction() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let mut cursor = db.execute(
        "CREATE TABLE people AS SELECT 1 AS id".into(),
        QueryOptions::new(1),
    );
    while cursor.next_page().await?.is_some() {}
    common::a_failed_script_leaves_no_transaction(db.as_ref(), "BEGIN", "people").await;
    Ok(())
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    common::a_design_creates_and_changes_a_table(
        db.as_ref(),
        Some("main".into()),
        ["VARCHAR", "BIGINT", "BLOB"],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() {
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id HUGEINT PRIMARY KEY, kind ENUM('a', 'b'), tags TEXT[], span INTERVAL,
                 pair STRUCT(a INT), moment TIMESTAMPTZ, seconds TIMESTAMP_S, small UTINYINT);;
               INSERT INTO castor_copy_own VALUES (1, 'b', ['a,b', NULL], INTERVAL 3 DAY, {'a': 1}, '2026-01-02 03:04:05+02',
                 '2026-01-02 03:04:05', 255)";
    transfer::exercise(config(":memory:"), Some("main"), [drop, own], None).await;
}

#[tokio::test]
async fn imports_convert_text_and_keep_defaults_and_keys() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    query(
        db.as_ref(),
        "CREATE TABLE \"the \"\"rows\" (id INT PRIMARY KEY, kept TEXT DEFAULT 'yes', boss INT REFERENCES \"the \"\"rows\"(id),
           big HUGEINT, price DECIMAL(38, 4), day DATE, stamp TIMESTAMP, moment TIMESTAMPTZ, clock TIME, span INTERVAL,
           who UUID, tags TEXT[], kind ENUM('a', 'b'), flag BOOLEAN, ratio DOUBLE, twice INT GENERATED ALWAYS AS (id * 2))",
    )
    .await?;
    let table = TableRef {
        schema: None,
        name: "the \"rows".into(),
    };
    let text = |text: &str| Value::Text(text.into());
    let columns = "ratio,id,boss,big,price,day,stamp,moment,clock,span,who,tags,kind,flag".split(',');
    let columns: Vec<String> = columns.map(String::from).collect();
    let row = |id: i64, boss: Value| {
        let mut row = vec![Value::Float(0.1), Value::Int(id), boss];
        row.extend(
            "170141183460469231731687303715884105727|1234567890123456789012345678901234.5678|2026-01-02|\
             2026-01-02 03:04:05.678901|2026-01-02 03:04:05+02|03:04:05|3 days|\
             00000000-0000-0000-0000-00000000000b|['a,b', NULL]|b|true"
                .split('|')
                .map(text),
        );
        row
    };
    for (rows, good) in [
        (vec![row(1, Value::Null), row(2, Value::Int(1))], true),
        (vec![row(3, Value::Null), row(1, Value::Null)], false),
        (vec![row(4, Value::Int(9))], false),
    ] {
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(ImportBatch::Rows(rows)).await.unwrap();
        tx.send(ImportBatch::Done).await.unwrap();
        let result = db.import(None, &table, &columns, rx, &Default::default()).await;
        assert_eq!(result.is_ok(), good, "{result:?}");
    }
    let rows = query(
        db.as_ref(),
        "SELECT id, kept, boss, twice, ratio, big::TEXT, price::TEXT, day::TEXT, stamp::TEXT, moment, clock::TEXT,
           span::TEXT, who::TEXT, tags[1], tags[2], kind::TEXT, flag FROM \"the \"\"rows\" ORDER BY id",
    )
    .await?;
    assert_eq!(rows.len(), 2);
    let expected = [
        Value::Int(2),
        text("yes"),
        Value::Int(1),
        Value::Int(4),
        Value::Float(0.1),
        text("170141183460469231731687303715884105727"),
        text("1234567890123456789012345678901234.5678"),
        text("2026-01-02"),
        text("2026-01-02 03:04:05.678901"),
        text("2026-01-02T01:04:05Z"),
        text("03:04:05"),
        text("3 days"),
        text("00000000-0000-0000-0000-00000000000b"),
        text("a,b"),
        Value::Null,
        text("b"),
        Value::Bool(true),
    ];
    assert_eq!(rows[1], expected);
    Ok(())
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() {
    transfer::match_structures(config(":memory:"), config(":memory:")).await;
}

#[tokio::test]
async fn invented_rows_fit_their_tables() {
    transfer::invent(config(":memory:")).await;
}

#[tokio::test]
async fn routines_are_listed_and_created_again() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    routines::routines_are_listed_and_created_again(
        db.as_ref(),
        &[
            (
                "macro main.Add One(a)",
                "CREATE MACRO \"Add One\"(a) AS a + 1, (a, b) AS a + b",
                "DROP MACRO \"Add One\"",
            ),
            (
                "macro main.price(net, tax)",
                "CREATE MACRO price(net, tax := 0.21) AS net * (1 + tax)",
                "DROP MACRO price",
            ),
            (
                "macro main.upto(n)",
                "CREATE MACRO upto(n) AS TABLE SELECT * FROM range(n) WHERE range <> 2",
                "DROP MACRO TABLE upto",
            ),
        ],
    )
    .await
}

#[tokio::test]
async fn a_script_returns_every_result() -> Result<(), DbError> {
    let db = connect(&config(":memory:")).await?;
    let setup = "CREATE TABLE people AS SELECT range AS id FROM range(1, 100)";
    query(db.as_ref(), setup).await?;
    let change = "UPDATE people SET id = id";
    common::a_script_returns_every_result(db.as_ref(), "people", change).await;
    Ok(())
}
