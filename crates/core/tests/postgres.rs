//! End-to-end tests of the PostgreSQL driver.
//!
//! They need a server and are skipped unless `CASTORDB_PG_URL` is set, e.g.:
//!
//! ```sh
//! docker run -d --name castordb-pg -e POSTGRES_PASSWORD=castordb -e POSTGRES_DB=castordb_test \
//!     -p 127.0.0.1:55432:5432 postgres:17-alpine
//! CASTORDB_PG_URL=postgres://postgres:castordb@127.0.0.1:55432/castordb_test cargo test -p castordb-core
//! ```
//!
//! Each test works in its own schema, so tests can run in parallel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::{
    connect, ConnectionConfig, DatabaseDriver, DbError, Page, PostgresConfig, QueryOptions, TableKind,
    TableRef, Value,
};

const ROWS: i64 = 1234;

mod common;

fn pg_url() -> Option<String> {
    std::env::var("CASTORDB_PG_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

/// Returns the server URL, or skips the test when none is configured.
macro_rules! require_pg {
    () => {
        match pg_url() {
            Some(url) => url,
            None => {
                eprintln!("skipped: set CASTORDB_PG_URL to run PostgreSQL tests");
                return;
            }
        }
    };
}

fn config(url: &str) -> PostgresConfig {
    PostgresConfig::from_url(url).expect("CASTORDB_PG_URL must be a valid postgres:// URL")
}

#[tokio::test]
async fn transactional_grid_edits() {
    let url = require_pg!();
    let driver = fixture(&url, "castor_edit").await;
    common::exercise_edits(driver.as_ref(), Some("castor_edit".into())).await;
}

async fn driver(url: &str) -> Arc<dyn DatabaseDriver> {
    connect(&ConnectionConfig::Postgres(config(url)))
        .await
        .expect("connect")
}

/// Runs `sql` to completion and returns every page.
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

/// Creates schema `schema` with a `people` table (ROWS rows covering the
/// common types) and a view.
async fn fixture(url: &str, schema: &str) -> Arc<dyn DatabaseDriver> {
    let driver = driver(url).await;
    let setup = format!(
        r"DROP SCHEMA IF EXISTS {schema} CASCADE;
          CREATE SCHEMA {schema};
          CREATE TABLE {schema}.people (
              id serial PRIMARY KEY,
              name text NOT NULL,
              score numeric(10, 2),
              active boolean,
              ratio double precision,
              small smallint,
              avatar bytea,
              created_at timestamptz,
              tags integer[]
          );
          CREATE VIEW {schema}.top_people AS SELECT * FROM {schema}.people WHERE score > 100;
          INSERT INTO {schema}.people (name, score, active, ratio, small, avatar, created_at, tags)
          SELECT 'person ' || g, g * 0.5, g % 2 = 0, g / 4.0, (g % 100)::smallint,
                 CASE WHEN g = 1 THEN '\xcafe'::bytea END,
                 timestamptz '2026-01-01 00:00:00+00' + g * interval '1 hour',
                 ARRAY[g, g + 1]
          FROM generate_series(1, {ROWS}) AS g;"
    );
    let pages = run_all(&driver, &setup, 100).await.expect("setup");
    let last = pages.last().expect("last page");
    assert_eq!(last.rows_affected, Some(ROWS as u64));
    driver
}

#[tokio::test]
async fn browse_uses_qualified_names_typed_predicates_and_literal_search() {
    use castordb_core::browse::{Browse, Operator, Sort};
    use castordb_core::DriverKind;
    let driver = fixture(&require_pg!(), "castor_browse").await;
    let table = TableRef {
        name: "people".into(),
        schema: Some("castor_browse".into()),
    };
    let page = run_all(&driver, "SELECT * FROM castor_browse.people LIMIT 1", 500)
        .await
        .unwrap();
    let mut view = Browse {
        search: "PERSON 12".into(),
        column: Some(2),
        operator: Operator::Greater,
        value: "615".into(),
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
    };
    let sql = |v: &Browse| v.sql(&table, DriverKind::Postgres, &page[0].columns).unwrap();
    let pages = run_all(&driver, &sql(&view), 500).await.unwrap();
    assert_eq!(pages[0].rows.len(), 4);
    assert_eq!(pages[0].rows[0][0], Value::Int(1234));
    view.search = r"\' OR TRUE --".into();
    assert!(run_all(&driver, &sql(&view), 500).await.unwrap()[0]
        .rows
        .is_empty());
}

#[tokio::test]
async fn wrong_password_is_reported() {
    let url = require_pg!();
    let bad = PostgresConfig {
        password: Some("definitely-wrong".into()),
        ..config(&url)
    };
    let started = Instant::now();
    let result = connect(&ConnectionConfig::Postgres(bad)).await;
    let Err(error) = result else {
        panic!("connecting with a wrong password must fail");
    };
    // The real cause is reported at once, not hidden behind a pool timeout.
    assert!(error.to_string().contains("password"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn unreachable_server_fails_fast_with_the_real_cause() {
    let _url = require_pg!();
    // Nothing listens on port 1 of localhost: the connection is refused.
    let unreachable = PostgresConfig {
        port: 1,
        ..PostgresConfig::default()
    };
    let started = Instant::now();
    let Err(error) = connect(&ConnectionConfig::Postgres(unreachable)).await else {
        panic!("connecting to a closed port must fail");
    };
    assert!(!error.to_string().contains("pool timed out"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn introspection_lists_tables_and_columns() {
    let url = require_pg!();
    let driver = fixture(&url, "t_introspection").await;

    let tables = driver.list_tables().await.expect("tables");
    let ours: Vec<_> = tables
        .iter()
        .filter(|t| t.table.schema.as_deref() == Some("t_introspection"))
        .map(|t| (t.table.name.as_str(), t.kind))
        .collect();
    assert_eq!(
        ours,
        [("people", TableKind::Table), ("top_people", TableKind::View)]
    );
    assert!(tables
        .iter()
        .all(|t| t.table.schema.as_deref() != Some("pg_catalog")));

    let table = TableRef {
        schema: Some("t_introspection".into()),
        name: "people".into(),
    };
    let columns = driver.list_columns(&table).await.expect("columns");
    let summary: Vec<_> = columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable, c.primary_key))
        .collect();
    assert_eq!(
        summary,
        [
            ("id", "integer", false, true),
            ("name", "text", false, false),
            ("score", "numeric", true, false),
            ("active", "boolean", true, false),
            ("ratio", "double precision", true, false),
            ("small", "smallint", true, false),
            ("avatar", "bytea", true, false),
            ("created_at", "timestamp with time zone", true, false),
            ("tags", "ARRAY", true, false),
        ]
    );
}

#[tokio::test]
async fn results_arrive_in_pages_with_decoded_types() {
    let url = require_pg!();
    let driver = fixture(&url, "t_paging").await;

    let pages = run_all(&driver, "SELECT * FROM t_paging.people ORDER BY id", 500)
        .await
        .expect("query");
    let sizes: Vec<_> = pages.iter().map(|p| p.rows.len()).collect();
    assert_eq!(sizes, [500, 500, 234]);

    let last = pages.last().expect("last page");
    assert!(last.done);
    // A SELECT reports no affected rows, even though PostgreSQL tags it "SELECT 1234".
    assert_eq!(last.rows_affected, Some(0));

    let types: Vec<_> = pages[0].columns.iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(
        types,
        [
            "INT4",
            "TEXT",
            "NUMERIC",
            "BOOL",
            "FLOAT8",
            "INT2",
            "BYTEA",
            "TIMESTAMPTZ",
            "INT4[]"
        ]
    );
    assert_eq!(
        pages[0].rows[0],
        vec![
            Value::Int(1),
            Value::Text("person 1".into()),
            Value::Text("0.50".into()),
            Value::Bool(false),
            Value::Float(0.25),
            Value::Int(1),
            Value::Bytes(vec![0xCA, 0xFE]),
            Value::Text("2026-01-01 01:00:00+00".into()),
            Value::Text("{1,2}".into()),
        ]
    );
    assert_eq!(pages[0].rows[1][3], Value::Bool(true));
    assert_eq!(pages[0].rows[1][6], Value::Null);
}

#[tokio::test]
async fn empty_result_still_has_columns() {
    let url = require_pg!();
    let driver = fixture(&url, "t_empty").await;
    let pages = run_all(&driver, "SELECT id, name FROM t_empty.people WHERE id < 0", 200)
        .await
        .expect("query");
    let [page] = pages.as_slice() else {
        panic!("expected exactly one page, got {}", pages.len());
    };
    assert!(page.rows.is_empty());
    let names: Vec<_> = page.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "name"]);
}

#[tokio::test]
async fn dml_script_sums_affected_rows() {
    let url = require_pg!();
    let driver = fixture(&url, "t_dml").await;
    let pages = run_all(
        &driver,
        "UPDATE t_dml.people SET active = true WHERE id <= 10;
         DELETE FROM t_dml.people WHERE id > 1200;",
        200,
    )
    .await
    .expect("script");
    let last = pages.last().expect("last page");
    assert_eq!(last.rows_affected, Some(10 + 34));
    assert!(last.rows.is_empty());
}

#[tokio::test]
async fn sql_errors_are_reported_through_the_cursor() {
    let url = require_pg!();
    let driver = driver(&url).await;
    let error = run_all(&driver, "SELECT * FROM does_not_exist", 200)
        .await
        .expect_err("must fail");
    assert!(error.to_string().contains("does_not_exist"), "{error}");
}

#[tokio::test]
async fn huge_result_is_streamed() {
    let url = require_pg!();
    let driver = driver(&url).await;
    // 100 million rows: only works because rows are streamed page by page.
    let mut cursor = driver.execute(
        "SELECT generate_series(1, 100000000) AS n".into(),
        QueryOptions::new(500),
    );
    let started = Instant::now();
    let first = cursor.next_page().await.expect("first page").expect("page");
    assert_eq!(first.rows.len(), 500);
    assert!(!first.done);
    assert_eq!(first.rows[0], vec![Value::Int(1)]);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "first page took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn cancel_stops_the_query_on_the_server() {
    let url = require_pg!();
    let driver = driver(&url).await;
    let marker = "castordb_cancel_test";
    let options = QueryOptions::new(100);
    let cancel = options.cancel.clone();
    let mut cursor = driver.execute(format!("SELECT pg_sleep(30), '{marker}'"), options);

    // Let the statement reach the server before cancelling.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = Instant::now();
    cancel.cancel();
    let result = cursor.next_page().await;
    assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    // The server-side backend must stop too (pg_cancel_backend), well before 30 s.
    let probe = format!(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE state = 'active' AND query LIKE '%pg_sleep(30), ''{marker}''%' AND pid <> pg_backend_pid()"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pages = run_all(&driver, &probe, 10).await.expect("probe");
        let still_running = pages[0].rows[0][0].clone();
        if still_running == Value::Int(0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "server query still running: {still_running:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
