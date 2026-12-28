//! End-to-end tests of the ClickHouse driver.
//!
//! They need a server and are skipped unless `CASTORDB_CLICKHOUSE_URL` is set, e.g.:
//!
//! ```sh
//! docker run -d --name castordb-clickhouse -e CLICKHOUSE_PASSWORD=castordb \
//!     -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1 -p 127.0.0.1:18123:8123 clickhouse/clickhouse-server:25.8
//! CASTORDB_CLICKHOUSE_URL=clickhouse://default:castordb@127.0.0.1:18123/default \
//!     cargo test -p castordb-core --test clickhouse
//! ```
//!
//! The user must be able to create databases and users: each test works in its own
//! database, so tests can run in parallel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::driver::connect_with_access;
use castordb_core::{
    connect, ClickHouseConfig, ConnectionConfig, DatabaseDriver, DbError, DriverKind, Page, QueryOptions,
    SslMode, TableKind, TableRef, Value,
};

const ROWS: i64 = 1234;

#[allow(dead_code)] // The transactional and foreign key checks do not apply.
mod common;
#[path = "common/permissions.rs"]
mod permissions;
#[path = "common/routines.rs"]
mod routines;
#[path = "common/transfer.rs"]
mod transfer;

fn url() -> Option<String> {
    let url = std::env::var("CASTORDB_CLICKHOUSE_URL").ok();
    let url = url.filter(|url| !url.is_empty());
    if url.is_none() {
        eprintln!("skipped: set CASTORDB_CLICKHOUSE_URL to run ClickHouse tests");
    }
    url
}

fn config(url: &str, database: &str) -> ConnectionConfig {
    let mut config =
        ClickHouseConfig::from_url(url).expect("CASTORDB_CLICKHOUSE_URL must be a valid clickhouse:// URL");
    config.database = database.into();
    ConnectionConfig::ClickHouse(config)
}

async fn run_all(
    driver: &Arc<dyn DatabaseDriver>,
    sql: &str,
    page_size: usize,
) -> Result<Vec<Page>, DbError> {
    let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(page_size));
    let mut pages = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        pages.push(page);
    }
    Ok(pages)
}

async fn first(driver: &Arc<dyn DatabaseDriver>, sql: &str) -> Value {
    let pages = run_all(driver, sql, 10)
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"));
    pages[0].rows[0][0].clone()
}

/// Recreates `database` with a `people` table (ROWS rows covering the common
/// types) and a view, and returns a driver connected to it.
async fn fixture(url: &str, database: &str) -> Result<Arc<dyn DatabaseDriver>, DbError> {
    let admin = connect(&config(url, "default")).await?;
    run_all(
        &admin,
        &format!("DROP DATABASE IF EXISTS {database}; CREATE DATABASE {database}"),
        10,
    )
    .await?;
    let driver = connect(&config(url, database)).await?;
    let pages = run_all(
        &driver,
        &format!(
            "CREATE TABLE people (
                 id Int32, name String, score Nullable(Decimal(10, 2)), active Bool, ratio Float64,
                 kind LowCardinality(Nullable(String)), avatar FixedString(2), created_at DateTime('UTC'),
                 big UInt64, tags Array(String), born Date32,
                 INDEX by_kind kind TYPE set(10) GRANULARITY 1
             ) ENGINE = MergeTree PARTITION BY id % 2 PRIMARY KEY id ORDER BY (id, name)
             SETTINGS index_granularity = 100;
             CREATE VIEW top_people AS SELECT * FROM people WHERE score > 100;
             CREATE MATERIALIZED VIEW by_tag ENGINE = MergeTree ORDER BY tag
                 AS SELECT arrayJoin(tags) AS tag, id FROM people WHERE id < 0;
             INSERT INTO people
             SELECT n, concat('person ', toString(n)), if(n = 2, NULL, n / 2), n % 2 = 0, n / 4,
                    if(n = 1, NULL, 'x'), unhex(if(n = 1, 'ff00', '6162')),
                    toDateTime('2026-01-01 00:00:00', 'UTC') + n, if(n = 1, 18446744073709551615, n),
                    [toString(n), 'it''s'], toDate32('1950-01-01') + n
             FROM (SELECT number + 1 AS n FROM numbers({ROWS}))"
        ),
        100,
    )
    .await?;
    assert_eq!(pages.last().expect("last page").rows_affected, Some(ROWS as u64));
    Ok(driver)
}

fn people() -> TableRef {
    TableRef {
        schema: None,
        name: "people".into(),
    }
}

#[tokio::test]
async fn introspection_lists_tables_views_and_columns() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_intro").await?;
    let tables = driver.list_tables().await?;
    let found: Vec<_> = tables.iter().map(|t| (t.table.name.as_str(), t.kind)).collect();
    // The table behind the materialized view stays hidden.
    assert_eq!(
        found,
        [
            ("by_tag", TableKind::View),
            ("people", TableKind::Table),
            ("top_people", TableKind::View)
        ]
    );
    let columns = driver.list_columns(&people()).await?;
    assert_eq!(columns.len(), 11);
    assert!(columns[0].primary_key && !columns[0].nullable && !columns[1].primary_key);
    assert_eq!(columns[2].data_type, "Nullable(Decimal(10, 2))");
    assert!(columns[2].nullable && columns[5].nullable);
    let schema = driver.schema().await?;
    assert_eq!(schema.tables.len(), 1);
    assert_eq!(schema.tables[0].columns, columns);
    Ok(())
}

#[tokio::test]
async fn results_arrive_in_pages_with_decoded_types() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_pages").await?;
    let pages = run_all(&driver, "SELECT * FROM people ORDER BY id;", 500).await?;
    assert_eq!(pages.len(), 3);
    assert_eq!(pages.iter().map(|p| p.rows.len()).sum::<usize>(), ROWS as usize);
    assert_eq!(pages[0].columns[7].type_name, "DateTime('UTC')");
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(
        pages[0].rows[0],
        [
            Value::Int(1),
            text("person 1"),
            text("0.5"),
            Value::Bool(false),
            Value::Float(0.25),
            Value::Null,
            Value::Bytes(vec![0xff, 0]),
            text("2026-01-01 00:00:01"),
            text("18446744073709551615"),
            text("['1','it\\'s']"),
            text("1950-01-02"),
        ]
    );
    assert_eq!(pages[0].rows[1][2], Value::Null);
    assert_eq!(pages[0].rows[1][8], Value::Int(2));

    let empty = run_all(&driver, "SELECT id, name FROM people WHERE id < 0", 10).await?;
    assert_eq!((empty[0].columns.len(), empty[0].rows.len()), (2, 0));
    let json = run_all(&driver, "SELECT 1 AS a FORMAT JSONEachRow", 10).await?;
    assert_eq!(json[0].columns[0].name, "JSONEachRow");
    assert_eq!(json[0].rows, [[text("{\"a\":1}")]]);
    // Bytes, tabs, line breaks and text that looks like a protocol error.
    let tricky = "SELECT unhex('5c4e090d0a00ff') AS b, '\\\\N' AS n, char(13) AS r";
    assert_eq!(
        run_all(&driver, tricky, 10).await?[0].rows[0],
        [Value::Bytes(b"\\N\t\r\n\0\xff".to_vec()), text("\\N"), text("\r")]
    );
    let marker = "SELECT arrayJoin(['__exception__', 'after']) AS a";
    let rows = &run_all(&driver, marker, 10).await?[0].rows;
    assert_eq!(rows[..], [[text("__exception__")], [text("after")]]);
    Ok(())
}

#[tokio::test]
async fn errors_are_reported_even_after_the_first_rows() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = connect(&config(&url, "default")).await?;
    let error = run_all(&driver, "SELECT * FROM missing_table", 10)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("missing_table") && error.to_string().ends_with("(UNKNOWN_TABLE)"),
        "{error}"
    );
    let sql = "SELECT number, throwIf(number = 2000000, 'too far') FROM numbers(3000000)";
    let mut cursor = driver.execute(sql.into(), QueryOptions::new(1000));
    let mut rows = 0;
    let error = loop {
        match cursor.next_page().await {
            Ok(Some(page)) => rows += page.rows.len(),
            Ok(None) => panic!("the error was lost after {rows} rows"),
            Err(error) => break error.to_string(),
        }
    };
    assert!(rows > 1000, "{rows}");
    assert!(
        error.starts_with("too far") && error.ends_with("(FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn scripts_share_a_session_and_keep_inline_data() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_scripts").await?;
    let pages = run_all(
        &driver,
        "SET max_threads = 1; CREATE TEMPORARY TABLE t (a Int32, b String);
         INSERT INTO t VALUES (1, 'it\\'s; x'), (2, 'y'); SELECT * FROM t ORDER BY a; SELECT 'later'",
        10,
    )
    .await?;
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].rows[0][1], Value::Text("it's; x".into()));
    assert_eq!(pages[1].rows[0], [Value::Text("later".into())]);
    assert_eq!(pages[1].rows_affected, Some(2));
    let current = run_all(&driver, "SELECT 1 WHERE 0; SELECT 1; USE system", 10).await?;
    assert!(current[0].rows.is_empty());
    for (script, database) in [
        ("SET max_threads = 1; SELECT currentDatabase()", "castor_scripts"),
        (
            "USE system; SET max_threads = 1; SELECT currentDatabase()",
            "system",
        ),
        ("SELECT currentDatabase()", "castor_scripts"),
    ] {
        assert_eq!(
            first(&driver, script).await,
            Value::Text(database.into()),
            "{script}"
        );
    }
    let error = run_all(&driver, "SET max_threads = 1", 10).await.unwrap_err();
    assert!(error.to_string().contains("no effect"), "{error}");
    run_all(
        &driver,
        "CREATE TABLE csv (a Int32, b String) ENGINE = Memory; INSERT INTO csv FORMAT CSV\n1,\"p;q\"\n2,'r;\n",
        10,
    )
    .await?;
    assert_eq!(
        first(
            &driver,
            "SELECT groupArray(b) FROM (SELECT b FROM csv ORDER BY a)"
        )
        .await,
        Value::Text("['p;q','\\'r;']".into())
    );
    Ok(())
}

#[tokio::test]
async fn read_only_blocks_writes_on_the_server() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let writer = fixture(&url, "castor_safe").await?;
    let driver = connect_with_access(&config(&url, "castor_safe"), true).await?;
    assert!(driver.is_read_only());
    assert_eq!(
        first(&driver, "/* x */ WITH 1 AS a SELECT a;").await,
        Value::Int(1)
    );
    assert!(!driver.list_tables().await?.is_empty());
    for sql in [
        "INSERT INTO people (id) VALUES (1)",
        "ALTER TABLE people DELETE WHERE 1",
        "SELECT 1; DROP TABLE people",
        "SET readonly = 0",
        "DROP TABLE people",
    ] {
        assert!(run_all(&driver, sql, 10).await.is_err(), "{sql}");
    }
    let error = run_all(&driver, "SELECT 1 SETTINGS readonly = 0", 10)
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::ReadOnly), "{error}");
    let (_, rows) = tokio::sync::mpsc::channel(1);
    let result = driver
        .import(None, &people(), &["id".into()], rows, &Default::default())
        .await;
    assert!(matches!(result, Err(DbError::ReadOnly)));

    // An account that may not change settings at all still works.
    let ConnectionConfig::ClickHouse(mut limited) = config(&url, "castor_safe") else {
        unreachable!()
    };
    run_all(
        &writer,
        "DROP USER IF EXISTS castor_limited;
         CREATE USER castor_limited IDENTIFIED BY 'o\\'k ñ' SETTINGS readonly = 1;
         GRANT SELECT ON castor_safe.* TO castor_limited",
        10,
    )
    .await?;
    limited.user = "castor_limited".into();
    limited.password = Some("o'k ñ".into());
    let limited = ConnectionConfig::ClickHouse(limited);
    for read_only in [false, true] {
        let driver = connect_with_access(&limited, read_only).await?;
        assert_eq!(
            first(&driver, "SELECT count() FROM people").await,
            Value::Int(ROWS)
        );
        driver.explain("SELECT * FROM people").await?;
        assert!(run_all(&driver, "INSERT INTO people (id) VALUES (1)", 10)
            .await
            .is_err());
    }
    Ok(())
}

#[tokio::test]
async fn cancelling_stops_the_query_on_the_server() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    for read_only in [false, true] {
        let driver = connect_with_access(&config(&url, "default"), read_only).await?;
        let mark = format!("castor_cancel_{read_only}");
        let options = QueryOptions::new(10);
        let cancel = options.cancel.clone();
        let sql =
            format!("SELECT count() AS {mark} FROM numbers(100000000000000) WHERE sipHash64(number) = 1");
        let mut cursor = driver.execute(sql, options);
        let count = format!(
            "SELECT count() FROM system.processes WHERE query LIKE '%{mark}%' AND query NOT LIKE '%processes%'"
        );
        let wait = |expected| {
            let (driver, count) = (Arc::clone(&driver), count.clone());
            async move {
                let started = Instant::now();
                while first(&driver, &count).await != Value::Int(expected) {
                    assert!(
                        started.elapsed() < Duration::from_secs(20),
                        "still not {expected}"
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        };
        wait(1).await;
        cancel.cancel();
        assert!(matches!(cursor.next_page().await, Err(DbError::Cancelled)));
        wait(0).await;
    }
    Ok(())
}

/// ClickHouse drops a client that reads nothing for 30 seconds, for example
/// while the user looks at the first page.
#[tokio::test]
#[ignore = "waits 65 seconds"]
async fn a_result_survives_a_long_pause() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = connect(&config(&url, "default")).await?;
    let sql = "SELECT number, repeat('x', 1000) FROM numbers(100000)";
    let mut cursor = driver.execute(sql.into(), QueryOptions::new(1000));
    let mut rows = cursor.next_page().await?.map_or(0, |page| page.rows.len());
    tokio::time::sleep(Duration::from_secs(65)).await;
    while let Some(page) = cursor.next_page().await? {
        rows += page.rows.len();
    }
    assert_eq!(rows, 100_000);
    Ok(())
}

/// Small pages come from memory, so asking for them often reads nothing either.
#[tokio::test]
#[ignore = "waits 40 seconds"]
async fn a_result_survives_slow_paging() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = connect(&config(&url, "default")).await?;
    let sql = "SELECT number, repeat('x', 1000) FROM numbers(100000)";
    let mut cursor = driver.execute(sql.into(), QueryOptions::new(10));
    let mut rows = 0;
    for _ in 0..10 {
        rows += cursor.next_page().await?.map_or(0, |page| page.rows.len());
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
    while let Some(page) = cursor.next_page().await? {
        rows += page.rows.len();
    }
    assert_eq!(rows, 100_000);
    Ok(())
}

#[tokio::test]
async fn browse_uses_typed_predicates_and_literal_search() -> Result<(), DbError> {
    use castordb_core::browse::{Browse, Operator, Sort};
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_browse").await?;
    let page = run_all(&driver, "SELECT * FROM people LIMIT 1", 500).await?;
    let sql = |v: &Browse| {
        v.sql(&people(), DriverKind::ClickHouse, &page[0].columns)
            .expect("sql")
    };
    let mut view = Browse {
        search: "PERSON 12".into(),
        column: Some(2),
        operator: Operator::Greater,
        value: "615".into(),
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        ..Browse::default()
    };
    let pages = run_all(&driver, &sql(&view), 500).await?;
    assert_eq!(pages[0].rows.len(), 4);
    assert_eq!(pages[0].rows[0][0], Value::Int(1234));
    view.search = "\\' OR 1=1 --".into();
    assert!(run_all(&driver, &sql(&view), 500).await?[0].rows.is_empty());
    // Every column compares with typed text, and exact values find their row.
    for (column, value) in [(0, "7"), (7, "2026-01-01 00:00:07"), (8, "7"), (10, "1950-01-08")] {
        let view = Browse {
            column: Some(column),
            operator: Operator::Equal,
            value: value.into(),
            ..Browse::default()
        };
        assert_eq!(
            run_all(&driver, &sql(&view), 500).await?[0].rows.len(),
            1,
            "{column}"
        );
    }
    let view = Browse {
        key: vec![("avatar".into(), Value::Bytes(vec![0xff, 0]))],
        ..Browse::default()
    };
    assert_eq!(run_all(&driver, &sql(&view), 500).await?[0].rows.len(), 1);
    common::parameters_keep_values(driver.as_ref()).await;
    Ok(())
}

#[tokio::test]
async fn explain_shows_what_the_indexes_skip() -> Result<(), DbError> {
    use castordb_core::plan::Access;
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_explain").await?;
    let plan = driver.explain("SELECT * FROM people WHERE id = 1").await?;
    let read = plan.iter().find(|s| s.access == Access::Index).expect("an index");
    assert!(read.detail.contains("PrimaryKey: 1/"), "{plan:?}");
    let plan = driver.explain("SELECT * FROM people WHERE name = 'x'").await?;
    assert!(plan.iter().any(|step| step.access == Access::Scan), "{plan:?}");
    assert!(driver.explain("SELECT 1; DROP TABLE people").await.is_err());
    assert_eq!(
        first(&driver, "SELECT count() FROM people").await,
        Value::Int(ROWS)
    );
    Ok(())
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_structure").await?;
    let before = driver.structure(&people()).await?;
    let keys: Vec<_> = before.keys.iter().map(|key| key.detail.as_str()).collect();
    assert_eq!(
        keys,
        ["PRIMARY KEY (id)", "ORDER BY (id, name)", "PARTITION BY (id % 2)"]
    );
    assert_eq!(before.indexes[0].detail, "set(10) (kind) GRANULARITY 1");
    assert!(!before.rebuilt && before.triggers.is_empty());
    let view = TableRef {
        schema: None,
        name: "top_people".into(),
    };
    assert!(driver.structure(&view).await?.sql.starts_with("CREATE VIEW"));
    run_all(&driver, "DROP TABLE people SYNC", 10).await?;
    assert!(driver.structure(&people()).await.is_err());
    run_all(&driver, &before.sql, 10).await?;
    assert_eq!(driver.structure(&people()).await?, before);
    Ok(())
}

#[tokio::test]
async fn imports_create_tables_and_report_partial_writes() -> Result<(), DbError> {
    use castordb_core::import::{import_file, ColumnType, ImportColumn, ImportPlan};
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_import").await?;
    let dir = tempfile::tempdir()?;
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).map(|()| path)
    };
    let plan = |path, table: &str, create, columns: &[(&str, ColumnType)]| ImportPlan {
        path,
        options: castordb_core::import::Options {
            delimiter: b',',
            has_header: true,
            sheet: 0,
        },
        table: TableRef {
            schema: None,
            name: table.into(),
        },
        create,
        columns: columns
            .iter()
            .enumerate()
            .map(|(source, (name, kind))| ImportColumn {
                source,
                name: (*name).into(),
                kind: *kind,
            })
            .collect(),
    };
    let import = |plan| import_file(Arc::clone(&driver), plan, Default::default(), |_| {});

    use ColumnType::{Boolean, Date, DateTime, Decimal, Integer, Text};
    let all = [
        ("i", Integer),
        ("t \"q\"", Text),
        ("d", Decimal),
        ("b", Boolean),
        ("day", Date),
        ("at", DateTime),
    ];
    let path = write(
        "all.csv",
        "i,t,d,b,day,at\n1,\"a\\N\tb\nc\",2.5,yes,1950-02-03,2026-01-02T03:04\n,,,,,\n",
    )?;
    assert_eq!(import(plan(path, "all types", true, &all)).await?, 2);
    let rows = run_all(&driver, "SELECT * FROM \"all types\" ORDER BY i NULLS LAST", 10).await?;
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(
        rows[0].rows[0],
        [
            Value::Int(1),
            text("a\\N\tb\nc"),
            Value::Float(2.5),
            Value::Bool(true),
            text("1950-02-03"),
            text("2026-01-02 03:04:00.000000"),
        ]
    );
    assert_eq!(rows[0].rows[1][1], text(""));
    assert_eq!(rows[0].rows[1].iter().filter(|v| v.is_null()).count(), 5);

    // Unlike CSV, JSON has text that is missing.
    let path = write("nulls.json", r#"[{"i": 1, "t": null}, {"i": 2, "t": ""}]"#)?;
    let columns = [("i", Integer), ("t", Text)];
    assert_eq!(import(plan(path, "nulls", true, &columns)).await?, 2);
    let rows = run_all(&driver, "SELECT t FROM nulls ORDER BY i", 10).await?;
    assert_eq!(rows[0].rows, [[Value::Null], [text("")]]);

    // A bad value removes the new table again, and a NULL does not become 0.
    let bad = write("bad.csv", "id,name\n1,a\nx,b\n")?;
    let two = [("id", Integer), ("name", Text)];
    assert!(import(plan(bad.clone(), "fresh", true, &two)).await.is_err());
    assert!(!driver
        .list_tables()
        .await?
        .iter()
        .any(|t| t.table.name == "fresh"));
    let null = write("null.csv", "id,name\n,b\n")?;
    let error = import(plan(null, "people", false, &two)).await.unwrap_err();
    assert!(error.to_string().contains("NULL"), "{error}");
    assert!(import(plan(bad, "people", false, &two)).await.is_err());
    assert_eq!(
        first(&driver, "SELECT count() FROM people").await,
        Value::Int(ROWS)
    );

    // Rows go in 16 MiB steps: a late error leaves the first ones, and says so.
    let long = "x".repeat(1000);
    let mut big = String::from("id,name\n");
    (0..20_000).for_each(|id| big.push_str(&format!("{id},{long}\n")));
    big.push_str("oops,b\n");
    let big = write("big.csv", &big)?;
    let error = import(plan(big, "people", false, &two))
        .await
        .unwrap_err()
        .to_string();
    let Value::Int(count) = first(&driver, "SELECT count() FROM people").await else {
        panic!("not a count");
    };
    assert!(count > ROWS, "{count}");
    assert!(
        error.contains("oops") && error.contains(&format!("{} rows were already added", count - ROWS)),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn exports_and_formatted_queries_keep_their_values() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = connect(&config(&url, "default")).await?;
    common::export_keeps_types(
        driver.as_ref(),
        "SELECT * FROM (SELECT 1 AS id, 'Café ☕ 東京' AS name, 2.5 AS score, NULL AS missing, '=1+1' AS formula \
         UNION ALL SELECT 2, 'second', -1.25, NULL, '@sum') ORDER BY id",
    )
    .await;
    common::formatting_keeps_results(
        driver.as_ref(),
        &["select number, 'a;b' as t, number % 2 = 0 ? 'even' : 'odd' as p from numbers(5) where number > 1 order by number desc"],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn connection_problems_are_explained() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let ConnectionConfig::ClickHouse(good) = config(&url, "default") else {
        unreachable!()
    };
    let fails = |config: ClickHouseConfig| async move {
        let error = connect(&ConnectionConfig::ClickHouse(config)).await.err();
        error.expect("must not connect").to_string()
    };
    let wrong = ClickHouseConfig {
        password: Some("wrong-secret".into()),
        ..good.clone()
    };
    assert!(!format!("{wrong:?}").contains("wrong-secret"));
    let error = fails(wrong).await;
    assert!(
        error.contains("password") && !error.contains("wrong-secret"),
        "{error}"
    );
    let missing = ClickHouseConfig {
        database: "no_such_db".into(),
        ..good.clone()
    };
    let error = fails(missing).await;
    assert!(error.contains("no_such_db"), "{error}");
    let tls = ClickHouseConfig {
        ssl_mode: SslMode::Require,
        ..good
    };
    let error = fails(tls).await;
    assert!(error.contains("does not use TLS"), "{error}");
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_insert").await?;
    let columns = "(id UInt64, `na\\\\me` String, score Nullable(Float64), price Nullable(Decimal(20, 4)), day Nullable(Date), \
                   at Nullable(DateTime64(6)), flag Bool, tags Array(Nullable(String)), pairs Map(String, UInt8), \
                   both Tuple(String, Int8), who Nullable(UUID), net Nullable(IPv4), kind Enum('a' = 1, 'b' = 2), \
                   low LowCardinality(String)) ENGINE = MergeTree ORDER BY id";
    common::inserts_rebuild_a_table(
        driver.as_ref(),
        &format!(
            "CREATE TABLE source {columns}; CREATE TABLE copy {columns};
             INSERT INTO source VALUES
               (1, 'O\\'Neil \\\\ ☕\\n', 0.1, 12345.6789, '2026-01-02', '2026-01-02 03:04:05.678901', true,
                ['a,b', NULL, '\\'\\\\'], {{'k': 1}}, ('x', -1), '00000000-0000-0000-0000-000000000001', '10.0.0.1', 'b', 'l'),
               (2, '', NULL, NULL, NULL, NULL, false, [], {{}}, ('', 0), NULL, NULL, 'a', ''),
               (18446744073709551615, 'x', -inf, -1, '1970-01-01', '1970-01-01', false, [], {{}}, ('', 0), NULL, NULL, 'a', '');"
        ),
        TableRef { schema: None, name: "copy".into() },
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_running_query_is_listed_and_stopped() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = connect(&config(&url, "default")).await?;
    common::a_running_query_is_listed_and_stopped(
        driver.as_ref(),
        "SELECT sum(sleepEachRow(1)) /* castor_slow */ FROM numbers(30) SETTINGS max_block_size = 1",
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn rows_match_another_engine() {
    let Some(url) = url() else { return };
    let types = [
        "Nullable(Bool)",
        "Nullable(Decimal(9, 2))",
        "Nullable(DateTime64(3))",
        "Nullable(Date)",
        "Nullable(UUID)",
        "Nullable(Float64)",
    ];
    common::rows_match_another_engine(config(&url, "default"), None, types, "ENGINE = MergeTree").await;
}

#[tokio::test]
async fn a_backup_can_be_run_again() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_backup").await?;
    let script = common::a_backup_can_be_run_again(
        driver.as_ref(),
        &[],
        [
            "CREATE TABLE `a table` (id UInt32, twice UInt32 MATERIALIZED id * 2, other UInt32 ALIAS id + 1, note String,
               INDEX notes note TYPE set(10) GRANULARITY 1) ENGINE = MergeTree ORDER BY id;
             INSERT INTO `a table` (id, note) SELECT number, 'it\\'s; ' || number FROM numbers(1500);
             CREATE VIEW z_view AS SELECT note FROM `a table`; CREATE VIEW a_view AS SELECT * FROM z_view;",
            "DROP TABLE by_tag; DROP TABLE top_people; DROP TABLE people; DROP TABLE a_view; DROP TABLE z_view; DROP TABLE `a table`",
            "INSERT INTO `a table` (id) VALUES (1)",
        ],
    )
    .await;
    assert!(script.contains("CREATE TABLE `a table`"), "{script}");
    Ok(())
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_design").await?;
    common::a_design_creates_and_changes_a_table(
        driver.as_ref(),
        None,
        ["String", "Nullable(UInt64)", "LowCardinality(String)"],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    for database in ["castor_copy", "castor_copy2"] {
        fixture(&url, database).await?.close().await;
    }
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id UInt64, tiny Int8, name LowCardinality(Nullable(String)), kind Enum8('a' = 1),
                 at DateTime64(3, 'UTC'), day Date, price Decimal64(4), who UUID, tags Array(String), flag Bool, ratio Float32)
                 ENGINE = MergeTree ORDER BY id;;
               INSERT INTO castor_copy_own VALUES (18446744073709551615, -1, NULL, 'a', '2026-01-02 03:04:05.678', '2026-01-02',
                 12.3456, '0a000000-0000-0000-0000-00000000000b', ['a', 'b'], true, 0.5)";
    let config = |database| config(&url, database);
    transfer::exercise(
        config("castor_copy"),
        None,
        [drop, own],
        Some((config("castor_copy2"), None, drop)),
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    for database in ["castor_sync", "castor_sync2"] {
        fixture(&url, database).await?.close().await;
    }
    transfer::match_structures(config(&url, "castor_sync"), config(&url, "castor_sync2")).await;
    Ok(())
}

#[tokio::test]
async fn invented_rows_fit_their_tables() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    fixture(&url, "castor_fake").await?.close().await;
    transfer::invent(config(&url, "castor_fake")).await;
    Ok(())
}

#[tokio::test]
async fn routines_are_listed_and_created_again() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = connect(&config(&url, "default")).await?;
    routines::routines_are_listed_and_created_again(
        driver.as_ref(),
        &[(
            "function castor_add_one",
            "CREATE FUNCTION castor_add_one AS (a) -> a + 1",
            "DROP FUNCTION castor_add_one",
        )],
    )
    .await
}

#[tokio::test]
async fn a_script_returns_every_result() -> Result<(), DbError> {
    let Some(url) = url() else { return Ok(()) };
    let driver = fixture(&url, "castor_results").await?;
    let change = "INSERT INTO people SELECT * FROM people WHERE 0";
    common::a_script_returns_every_result(driver.as_ref(), "people", change).await;
    Ok(())
}

#[tokio::test]
async fn users_and_permissions_are_shown() -> Result<(), DbError> {
    let Some(url) = url() else {
        return Ok(());
    };
    let admin = fixture(&url, "castor_perm").await?;
    let clean =
        "DROP USER IF EXISTS castor_ana, castor_all; DROP ROLE IF EXISTS `castor readers`, castor_base";
    permissions::run(admin.as_ref(), clean).await;
    let create = "CREATE TABLE perm_other (id Int32) ENGINE = MergeTree ORDER BY id;
         CREATE ROLE castor_base; CREATE ROLE `castor readers`; GRANT castor_base TO `castor readers`;
         CREATE USER castor_ana IDENTIFIED BY 'castor-secret'; CREATE USER castor_all IDENTIFIED WITH no_password;
         GRANT `castor readers` TO castor_ana; GRANT SELECT ON castor_per*.* TO castor_base;
         GRANT INSERT(id, name) ON castor_perm.people TO castor_ana;
         GRANT ALTER DELETE ON castor_perm.perm_* TO castor_ana;
         GRANT SELECT, TRUNCATE ON *.* TO castor_all; REVOKE SELECT ON castor_perm.perm_other FROM castor_all;
         REVOKE SELECT(name) ON castor_perm.people FROM castor_all";
    permissions::run(admin.as_ref(), create).await;
    let accounts = permissions::accounts(admin.as_ref(), true).await;
    let ana = permissions::find(&accounts, "castor_ana");
    assert_eq!(
        (ana.role, ana.member_of.as_slice()),
        (false, ["castor readers".to_owned()].as_slice())
    );
    assert!(permissions::find(&accounts, "castor_base").role);
    let all = ["people: SELECT (some columns), TRUNCATE", "perm_other: TRUNCATE"];
    permissions::can(admin.as_ref(), "castor_all", &all).await;

    let ConnectionConfig::ClickHouse(mut limited) = config(&url, "castor_perm") else {
        unreachable!()
    };
    limited.user = "castor_ana".into();
    limited.password = Some("castor-secret".into());
    let limited = connect(&ConnectionConfig::ClickHouse(limited)).await?;
    let accounts = permissions::accounts(limited.as_ref(), false).await;
    let ana = permissions::find(&accounts, "castor_ana");
    assert!(ana.current && ana.member_of == ["castor readers"]);
    let ana = [
        "people: SELECT, INSERT (some columns)",
        "perm_other: SELECT, ALTER DELETE",
    ];
    for driver in [&admin, &limited] {
        permissions::can(driver.as_ref(), "castor_ana", &ana).await;
    }
    limited.close().await;
    permissions::run(admin.as_ref(), clean).await;
    Ok(())
}
