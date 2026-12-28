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
#[path = "common/permissions.rs"]
mod permissions;
#[path = "common/routines.rs"]
mod routines;
#[path = "common/transaction.rs"]
mod transaction;
#[path = "common/transfer.rs"]
mod transfer;

#[tokio::test]
async fn read_only_blocks_writes_but_preserves_browsing() -> Result<(), DbError> {
    let Some(url) = pg_url() else { return Ok(()) };
    let _writer = fixture(&url, "castor_safe").await;
    let config = ConnectionConfig::Postgres(config(&url));
    let driver = castordb_core::driver::connect_with_access(&config, true).await?;
    let pages = run_all(&driver, "SHOW transaction_read_only", 10).await?;
    assert_eq!(pages[0].rows[0][0], Value::Text("on".into()));
    assert!(run_all(
        &driver,
        "WITH gone AS (DELETE FROM castor_safe.people RETURNING id) SELECT * FROM gone",
        10
    )
    .await
    .is_err());
    common::exercise_read_only(driver.as_ref(), Some("castor_safe".into())).await
}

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
async fn formatted_sql_returns_the_same_rows() {
    let url = require_pg!();
    let driver = driver(&url).await;
    common::formatting_keeps_results(
        driver.as_ref(),
        &[
            "with t(id, doc, tags) as (values (1, '{\"name\": \"a\"}'::jsonb, array['x','y']), \
             (2, '{\"name\": \"b\"}'::jsonb, array['y'])) select id, doc->>'name' as name, doc #> '{name}', \
             tags[1], tags @> array['x'] as has_x, E'tab\\there', $q$ keep  ;  'this' $q$::text as body, \
             \"id\"::text || '-' as \"Label\", case when id::int % 2 = 0 then 'even' else 'odd' end \
             from t where id is distinct from 3 and doc ? 'name' order by 1",
            "select string_agg(g::text, ',' order by g desc) filter (where g > 1), count(*) \
             from generate_series(1, 4) as g(g) having count(*) <> -1",
            "select g, sum(g) over (partition by g % 2 order by g) from generate_series(1, 4) as g(g) \
             order by g limit 2",
            "drop table if exists formatted_upsert; create temp table formatted_upsert (id int primary key, label text); \
             insert into formatted_upsert values (1, 'a') on conflict (id) do update set label = excluded.label \
             returning id, label",
        ],
    )
    .await;
}

#[tokio::test]
async fn explain_reports_estimates_without_executing_writes() -> Result<(), DbError> {
    use castordb_core::plan::Access;
    let Some(url) = pg_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_explain").await;
    let plan = driver
        .explain("SELECT * FROM castor_explain.people WHERE id = 1")
        .await?;
    assert!(plan.iter().any(|step| step.access == Access::Index));
    assert!(plan[0].cost.is_some() && plan[0].rows.is_some());
    driver.explain("DELETE FROM castor_explain.people").await?;
    assert!(driver
        .explain("SELECT 1; DELETE FROM castor_explain.people")
        .await
        .is_err());
    let pages = run_all(&driver, "SELECT COUNT(*) FROM castor_explain.people", 10).await?;
    assert_eq!(pages[0].rows[0][0], Value::Int(ROWS));
    Ok(())
}

#[tokio::test]
async fn compare_detects_changed_columns_and_foreign_key_targets() -> Result<(), DbError> {
    use castordb_core::schema::compare::{compare, Kind};
    let Some(url) = pg_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_compare").await;
    let before = driver.schema().await?;
    run_all(
        &driver,
        "ALTER TABLE castor_compare.people
        ADD COLUMN manager_id INTEGER REFERENCES castor_compare.people(id),
        ALTER COLUMN name DROP NOT NULL",
        10,
    )
    .await?;
    let after = driver.schema().await?;
    let changes = compare((&before, driver.kind()), (&after, driver.kind()));
    // Other tests may create unrelated schemas on the same server.
    let local: Vec<_> = changes
        .iter()
        .filter(|d| d.table == "castor_compare.people")
        .collect();
    assert_eq!(local.len(), 2);
    assert_eq!(local[0].kind(), Kind::Added);
    assert!(local[0]
        .after
        .as_deref()
        .is_some_and(|s| s.contains("castor_compare.people.id")));
    assert_eq!(local[1].kind(), Kind::Changed);
    Ok(())
}

#[tokio::test]
async fn diagram_distinguishes_cross_schema_and_self_references() {
    let url = require_pg!();
    let driver = fixture(&url, "castor_diagram").await;
    run_all(
        &driver,
        "DROP SCHEMA IF EXISTS castor_details CASCADE;
        CREATE SCHEMA castor_details;
        CREATE TABLE castor_details.people (
          id INT PRIMARY KEY, parent INT REFERENCES castor_details.people(id),
          owner_id INT REFERENCES castor_diagram.people(id));",
        10,
    )
    .await
    .unwrap();
    let schema = driver.schema().await.unwrap();
    let mut count = 0;
    for link in &schema.links {
        let src = &schema.tables[link.from.table];
        if src.table.schema.as_deref() != Some("castor_details") {
            continue;
        }
        let dst = &schema.tables[link.to.table];
        let expected = if src.columns[link.from.column].name == "parent" {
            "castor_details"
        } else {
            "castor_diagram"
        };
        assert_eq!(dst.table.schema.as_deref(), Some(expected));
        assert!(dst.columns[link.to.column].primary_key);
        count += 1;
    }
    assert_eq!(count, 2);
}

#[tokio::test]
async fn foreign_keys_lead_to_their_rows() -> Result<(), DbError> {
    let Some(url) = pg_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_references").await;
    run_all(
        &driver,
        "DROP SCHEMA IF EXISTS castor_geo CASCADE; CREATE SCHEMA castor_geo;",
        10,
    )
    .await?;
    common::exercise_references(
        driver.as_ref(),
        Some("castor_references".into()),
        Some("castor_geo".into()),
    )
    .await?;
    // A key to a partitioned table leads to the table, not to each partition.
    run_all(
        &driver,
        "CREATE TABLE castor_geo.parts (id INT PRIMARY KEY) PARTITION BY RANGE (id);
        CREATE TABLE castor_geo.parts_low PARTITION OF castor_geo.parts FOR VALUES FROM (0) TO (10);
        CREATE TABLE castor_geo.uses (part INT REFERENCES castor_geo.parts (id));",
        10,
    )
    .await?;
    let uses = TableRef {
        schema: Some("castor_geo".into()),
        name: "uses".into(),
    };
    let schema = driver.schema().await?;
    let found = schema.references(&uses, "part", |_| Some(Value::Int(1)));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].table.name, "parts");
    Ok(())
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
        ..Browse::default()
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

/// CSV import goes through `COPY` in one transaction: a new table gets the
/// detected types, and a row the server rejects rolls back every row.
#[tokio::test]
async fn csv_import_copies_rows_and_rolls_back_on_error() {
    use castordb_core::import::{self, ImportColumn, ImportPlan};
    use tokio_util::sync::CancellationToken;

    let url = require_pg!();
    let schema = "csv_import";
    let driver = driver(&url).await;
    run_all(
        &driver,
        &format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema};
             CREATE TABLE {schema}.scores (who text NOT NULL, points integer CHECK (points < 5000));"
        ),
        100,
    )
    .await
    .expect("setup");

    let dir = tempfile::tempdir().expect("temp dir");
    let csv = dir.path().join("people.csv");
    let mut text = String::from("id;name;score;active;born;note\n");
    for n in 1..=ROWS {
        text.push_str(&format!(
            "{n};\"person \"\"{n}\"\"\";{n}.5;{};2000-01-{:02};\n",
            n % 2 == 0,
            n % 28 + 1
        ));
    }
    std::fs::write(&csv, &text).expect("write csv");
    let preview = import::preview(&csv, None).expect("preview");
    assert_eq!(preview.options.delimiter, b';');
    let plan = ImportPlan {
        path: csv.clone(),
        options: preview.options,
        table: TableRef {
            schema: Some(schema.into()),
            name: "People".into(),
        },
        create: true,
        columns: (0..preview.headers.len())
            .map(|source| ImportColumn {
                source,
                name: preview.headers[source].clone(),
                kind: preview.types[source],
            })
            .collect(),
    };
    let rows = import::import_file(
        Arc::clone(&driver),
        plan.clone(),
        CancellationToken::new(),
        |_| {},
    )
    .await
    .expect("import");
    assert_eq!(rows, ROWS as u64);
    let pages = run_all(
        &driver,
        &format!(
            r#"SELECT count(*), sum(score)::float8, count(*) FILTER (WHERE active),
                      pg_typeof(born)::text, min(name), count(note), count(*) FILTER (WHERE note = '')
               FROM {schema}."People" GROUP BY pg_typeof(born)"#
        ),
        10,
    )
    .await
    .expect("check");
    assert_eq!(
        pages[0].rows[0],
        [
            Value::Int(ROWS),
            Value::Float((1..=ROWS).map(|n| n as f64 + 0.5).sum()),
            Value::Int(ROWS / 2),
            Value::Text("date".into()),
            Value::Text("person \"1\"".into()),
            Value::Int(ROWS),
            Value::Int(ROWS),
        ]
    );

    // Existing table, two mapped columns; the last row breaks the CHECK.
    std::fs::write(&csv, format!("{text}5000;late;1.5;true;2000-01-01;\n")).expect("write csv");
    let into_scores = ImportPlan {
        table: TableRef {
            schema: Some(schema.into()),
            name: "scores".into(),
        },
        create: false,
        columns: vec![
            ImportColumn {
                source: 1,
                name: "who".into(),
                kind: import::ColumnType::Text,
            },
            ImportColumn {
                source: 0,
                name: "points".into(),
                kind: import::ColumnType::Integer,
            },
        ],
        ..plan
    };
    let error = import::import_file(Arc::clone(&driver), into_scores, CancellationToken::new(), |_| {})
        .await
        .expect_err("check violation");
    assert!(error.to_string().contains("scores_points_check"), "{error}");
    let left = run_all(&driver, &format!("SELECT count(*) FROM {schema}.scores"), 10)
        .await
        .expect("count");
    assert_eq!(left[0].rows[0], [Value::Int(0)]);

    run_all(&driver, &format!("DROP SCHEMA {schema} CASCADE"), 10)
        .await
        .expect("cleanup");
}

#[tokio::test]
async fn excel_and_parquet_export_keep_types_unicode_and_nulls() {
    let driver = driver(&require_pg!()).await;
    common::export_keeps_types(driver.as_ref(), "SELECT 1 AS id, 'Café ☕ 東京' AS name, 2.5::float8 AS score, NULL AS missing, '=1+1' AS formula UNION ALL SELECT 2, 'second', -1.25, NULL, '@sum' ORDER BY id").await;
}

#[tokio::test]
async fn query_parameters_keep_their_values() {
    let driver = driver(&require_pg!()).await;
    common::parameters_keep_values(driver.as_ref()).await;
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let Some(url) = pg_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_structure").await;
    run_all(
        &driver,
        "CREATE FUNCTION castor_structure.log() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
        10,
    )
    .await?;
    let structure = common::exercise_structure(
        driver.as_ref(),
        Some("castor_structure".into()),
        "seq BIGSERIAL, uid INT GENERATED ALWAYS AS IDENTITY, tags TEXT[], at TIMESTAMPTZ(3) DEFAULT now(), \
         total NUMERIC GENERATED ALWAYS AS (price * 2) STORED, code TEXT COLLATE \"C\",",
        Some((
            "CREATE TRIGGER st_log BEFORE INSERT OR UPDATE ON {s} \
             FOR EACH ROW EXECUTE FUNCTION castor_structure.log()",
            "BEFORE INSERT OR UPDATE",
        )),
    )
    .await?;
    assert!(structure.rebuilt);
    for part in [
        "seq bigserial NOT NULL",
        "uid integer GENERATED ALWAYS AS IDENTITY NOT NULL",
        "at timestamp(3) with time zone DEFAULT now()",
        "STORED",
        "COLLATE pg_catalog.\"C\"",
    ] {
        assert!(structure.sql.contains(part), "{part}\n{}", structure.sql);
    }
    for sql in [
        "CREATE TABLE castor_structure.parts (id INT, day DATE) PARTITION BY RANGE (day)",
        "CREATE MATERIALIZED VIEW castor_structure.totals AS SELECT 1 AS n",
        "CREATE INDEX totals_n ON castor_structure.totals (n) WHERE n > 0",
    ] {
        run_all(&driver, sql, 10).await?;
    }
    let table = |name: &str| TableRef {
        schema: Some("castor_structure".into()),
        name: name.into(),
    };
    let parts = driver.structure(&table("parts")).await?;
    assert!(
        parts.sql.ends_with(") PARTITION BY RANGE (day);"),
        "{}",
        parts.sql
    );
    let totals = driver.structure(&table("totals")).await?;
    assert_eq!(totals.indexes[0].detail, "btree (n) WHERE (n > 0)");
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() {
    let driver = fixture(&require_pg!(), "castor_insert").await;
    let columns = "(id BIGINT PRIMARY KEY, \"na\"\"me\" TEXT, score FLOAT8, small REAL, price NUMERIC, raw BYTEA, day DATE, \
                   at TIMESTAMPTZ, span INTERVAL, flag BOOL, bits BIT(3), doc JSONB, tags TEXT[], who UUID, net INET, range INT4RANGE, \
                   never DATE, blank BYTEA)";
    common::inserts_rebuild_a_table(
        driver.as_ref(),
        &format!(
            "CREATE TABLE castor_insert.source {columns}; CREATE TABLE castor_insert.copy {columns};
             INSERT INTO castor_insert.source VALUES
               (1, E'O''Neil \\\\ ☕\\n', 0.1, 0.1, 12345.6789, '\\x00ff', '2026-01-02', '2026-01-02 03:04:05.678901+02',
                '1 day 02:03', true, B'101', '{{\"a\": \"x\\\\y\"}}', ARRAY['a,b', NULL, '\"'],
                '00000000-0000-0000-0000-000000000001', '10.0.0.1/8', '[1,5)', NULL, NULL),
               (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (-9223372036854775808, '', '-Infinity', '1e30', '1e40', '', 'infinity', '-infinity', '0', false, B'000',
                '[]', ARRAY[]::TEXT[], NULL, '::1', 'empty', NULL, NULL);"
        ),
        TableRef { schema: Some("castor_insert".into()), name: "copy".into() },
    )
    .await;
}

#[tokio::test]
async fn a_running_query_is_listed_and_stopped() {
    let url = require_pg!();
    let driver = driver(&url).await;
    common::a_running_query_is_listed_and_stopped(
        driver.as_ref(),
        "SELECT 1 /* castor_slow */ FROM pg_sleep(30)",
    )
    .await;
    let config = ConnectionConfig::Postgres(PostgresConfig::from_url(&url).expect("url"));
    let reader = castordb_core::driver::connect_with_access(&config, true)
        .await
        .expect("read-only");
    let query = castordb_core::activity::Running {
        id: "1".into(),
        user: String::new(),
        database: String::new(),
        client: String::new(),
        seconds: 0.0,
        state: String::new(),
        sql: String::new(),
    };
    let refused = castordb_core::activity::stop(reader.as_ref(), &query).await;
    assert!(matches!(refused, Err(DbError::Edit(_))), "{refused:?}");
}

#[tokio::test]
async fn rows_match_another_engine() {
    let config = PostgresConfig::from_url(&require_pg!()).expect("url");
    let types = ["BOOLEAN", "NUMERIC", "TIMESTAMP", "DATE", "UUID", "FLOAT8"];
    common::rows_match_another_engine(ConnectionConfig::Postgres(config), Some("public"), types, "").await;
}

#[tokio::test]
async fn transactions() {
    let url = require_pg!();
    let driver = driver(&url).await;
    run_all(&driver, "DROP TABLE IF EXISTS tx_people, tx_other", 10)
        .await
        .expect("clean");
    let config = PostgresConfig::from_url(&url).expect("url");
    transaction::exercise(ConnectionConfig::Postgres(config)).await;
}

#[tokio::test]
async fn a_backup_can_be_run_again() {
    let driver = driver(&require_pg!()).await;
    let drop = "DROP SCHEMA IF EXISTS castor_backup, \"castor 2\" CASCADE";
    let mut cursor = driver.execute(drop.into(), QueryOptions::new(1));
    while cursor.next_page().await.expect("drop").is_some() {}
    common::a_backup_can_be_run_again(
        driver.as_ref(),
        &["castor_backup", "castor 2"],
        [
            "CREATE SCHEMA castor_backup; CREATE SCHEMA \"castor 2\"; SET search_path = castor_backup;
             CREATE TYPE mood AS ENUM ('sad', 'it''s');
             CREATE TABLE parent (id SERIAL PRIMARY KEY, next INT REFERENCES parent, feelings mood[], code INT);
             CREATE UNIQUE INDEX codes ON parent (code);
             CREATE TABLE \"castor 2\".\"a 'child\" (\"i'd\" INT GENERATED ALWAYS AS IDENTITY (START 5) PRIMARY KEY,
               parent INT REFERENCES parent, code INT REFERENCES parent (code),
               twice INT GENERATED ALWAYS AS (parent * 2) STORED, note TEXT CHECK (note <> ''));
             ALTER TABLE parent ADD child INT REFERENCES \"castor 2\".\"a 'child\";
             CREATE TABLE days (day DATE, id INT, PRIMARY KEY (day, id)) PARTITION BY RANGE (day);
             CREATE TABLE days_2026 PARTITION OF days FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
             CREATE TABLE days_rest PARTITION OF days DEFAULT; CREATE INDEX ids ON days (id);
             INSERT INTO days VALUES ('2026-05-01', 1), ('2020-01-01', 2);
             INSERT INTO parent (feelings, code) SELECT ARRAY['it''s', 'sad']::mood[], n FROM generate_series(1, 1500) n;
             INSERT INTO \"castor 2\".\"a 'child\" (parent, code, note) VALUES (2, 3, E'back\\\\slash; \\n:one'), (NULL, NULL, NULL);
             UPDATE parent SET next = id + 1, child = 5 WHERE id < 1500;
             CREATE FUNCTION wipe() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.feelings := NULL; RETURN NEW; END $$;
             CREATE TRIGGER wipe BEFORE INSERT ON parent FOR EACH ROW EXECUTE FUNCTION wipe();
             CREATE VIEW z_view AS SELECT note FROM \"castor 2\".\"a 'child\"; CREATE VIEW a_view AS SELECT * FROM z_view;
             CREATE MATERIALIZED VIEW kept AS SELECT count(*) AS n FROM parent; CREATE UNIQUE INDEX kept_n ON kept (n);
             RESET search_path",
            drop,
            "INSERT INTO castor_backup.parent (code) VALUES (NULL);
             INSERT INTO \"castor 2\".\"a 'child\" (parent) VALUES (1);",
        ],
    )
    .await;
}

#[tokio::test]
async fn a_failed_script_leaves_no_transaction() {
    let driver = driver(&require_pg!()).await;
    let setup = "DROP SCHEMA IF EXISTS castor_failed CASCADE; CREATE SCHEMA castor_failed; \
                 CREATE TABLE castor_failed.people AS SELECT 1 AS id";
    let mut cursor = driver.execute(setup.into(), QueryOptions::new(1));
    while cursor.next_page().await.expect("setup").is_some() {}
    common::a_failed_script_leaves_no_transaction(driver.as_ref(), "BEGIN", "castor_failed.people").await;
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() {
    let driver = driver(&require_pg!()).await;
    let setup = "DROP SCHEMA IF EXISTS castor_design CASCADE; CREATE SCHEMA castor_design";
    let mut cursor = driver.execute(setup.into(), QueryOptions::new(1));
    while cursor.next_page().await.expect("setup").is_some() {}
    let types = ["varchar(20)", "bigint", "character varying(50)"];
    common::a_design_creates_and_changes_a_table(driver.as_ref(), Some("castor_design".into()), types).await;
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() {
    let url = require_pg!();
    let config = || ConnectionConfig::Postgres(PostgresConfig::from_url(&url).expect("url"));
    let clean = |schema: &str| {
        format!("DROP SCHEMA IF EXISTS {schema} CASCADE;; DROP TYPE IF EXISTS castor_mood;; CREATE SCHEMA {schema}")
    };
    let own = "CREATE TABLE castor_here.castor_copy_own (id serial PRIMARY KEY, code char(3), price numeric, span interval,
                 tags text[], doc jsonb, at timestamptz(3), clock timetz, ip inet, place point, bits bit(4), small smallint);;
               INSERT INTO castor_here.castor_copy_own VALUES
                 (1, 'ab', 1234567890.0123456789, '1 day 02:03', '{a,\"b c\",NULL}', '{\"b\": [1, null]}',
                  '2026-01-02 03:04:05.678+05:30', '03:04:05+02', '10.0.0.1/8', '(1.5,2)', '1010', 7),
                 (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)";
    transfer::exercise(
        config(),
        Some("castor_here"),
        [&clean("castor_here"), own],
        Some((config(), Some("castor_there"), &clean("castor_there"))),
    )
    .await;
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() {
    let url = require_pg!();
    let driver = driver(&url).await;
    for name in ["castor_sync", "castor_sync2"] {
        for sql in [
            format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
            format!("CREATE DATABASE {name}"),
        ] {
            let mut cursor = driver.execute(sql, QueryOptions::new(1));
            while cursor.next_page().await.expect("database").is_some() {}
        }
    }
    let config = |database: &str| {
        let mut config = PostgresConfig::from_url(&url).expect("url");
        config.database = database.into();
        ConnectionConfig::Postgres(config)
    };
    transfer::match_structures(config("castor_sync"), config("castor_sync2")).await;

    let new = "CREATE SCHEMA \"Shop\";; CREATE TYPE castor_mood AS ENUM ('good', 'bad');;
        CREATE TABLE \"Shop\".castor_sync_places (a INT, b INT, mood castor_mood, PRIMARY KEY (a, b));;
        CREATE TABLE castor_sync_many (id SERIAL PRIMARY KEY, n INT GENERATED ALWAYS AS IDENTITY, a INT, b INT, price NUMERIC(9, 2) NOT NULL DEFAULT 0,
          double NUMERIC GENERATED ALWAYS AS (price * 2) STORED, mood castor_mood DEFAULT 'good', tags TEXT[] DEFAULT '{}',
          FOREIGN KEY (b, a) REFERENCES \"Shop\".castor_sync_places (b, a) ON UPDATE CASCADE ON DELETE SET NULL)";
    // The key is the same with its columns in another order.
    let new = new.replace("PRIMARY KEY (a, b)", "PRIMARY KEY (b, a)");
    let there = "CREATE TABLE castor_sync_many (id INT NOT NULL, a INT, PRIMARY KEY (id));; INSERT INTO castor_sync_many VALUES (1, NULL)";
    transfer::match_own(config("castor_sync"), config("castor_sync2"), [&new, there], &[]).await;
}

#[tokio::test]
async fn invented_rows_fit_their_tables() {
    let url = require_pg!();
    let driver = driver(&url).await;
    for sql in [
        "DROP DATABASE IF EXISTS castor_fake WITH (FORCE)",
        "CREATE DATABASE castor_fake",
    ] {
        let mut cursor = driver.execute(sql.into(), QueryOptions::new(1));
        while cursor.next_page().await.expect("database").is_some() {}
    }
    let mut config = PostgresConfig::from_url(&url).expect("url");
    config.database = "castor_fake".into();
    transfer::invent(ConnectionConfig::Postgres(config)).await;
}

#[tokio::test]
async fn routines_are_listed_and_created_again() {
    let driver = driver(&require_pg!()).await;
    let mut cursor = driver.execute(
        "DROP SCHEMA IF EXISTS castor_code CASCADE; CREATE SCHEMA castor_code".into(),
        QueryOptions::new(10),
    );
    while cursor.next_page().await.expect("schema").is_some() {}
    routines::routines_are_listed_and_created_again(
        driver.as_ref(),
        &[
            (
                "function castor_code.Add One(a integer)",
                "CREATE FUNCTION castor_code.\"Add One\"(a int) RETURNS int LANGUAGE plpgsql
                 AS $$ BEGIN a := a; RETURN a + 1; END $$",
                "DROP FUNCTION castor_code.\"Add One\"(int)",
            ),
            (
                "procedure castor_code.tidy(IN note text)",
                "CREATE PROCEDURE castor_code.tidy(note text) LANGUAGE sql AS 'SELECT 1; SELECT note'",
                "DROP PROCEDURE castor_code.tidy(text)",
            ),
        ],
    )
    .await
    .expect("routines");
}

#[tokio::test]
async fn a_script_returns_every_result() {
    let driver = fixture(&require_pg!(), "castor_results").await;
    let change = "UPDATE castor_results.people SET active = true";
    common::a_script_returns_every_result(driver.as_ref(), "castor_results.people", change).await;
}

#[tokio::test]
async fn users_and_permissions_are_shown() {
    let url = require_pg!();
    let admin = driver(&url).await;
    let clean = "DO $$ BEGIN
           IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'castor ana') THEN
             DROP OWNED BY \"castor ana\", castor_readers, castor_base CASCADE;
             DROP ROLE \"castor ana\", castor_readers, castor_base;
           END IF; END $$";
    permissions::run(admin.as_ref(), clean).await;
    permissions::run(
        admin.as_ref(),
        "DROP SCHEMA IF EXISTS castor_perm CASCADE; DROP SCHEMA IF EXISTS castor_perm_closed CASCADE;
         CREATE SCHEMA castor_perm; CREATE SCHEMA castor_perm_closed;
         CREATE TABLE castor_perm.perm_people (id int, name text);
         CREATE TABLE castor_perm.perm_mine (id int);
         CREATE VIEW castor_perm.perm_view AS SELECT 1 AS one;
         CREATE TABLE castor_perm_closed.perm_closed (id int);
         CREATE ROLE castor_base; CREATE ROLE castor_readers IN ROLE castor_base;
         CREATE ROLE \"castor ana\" LOGIN PASSWORD 'castor-secret' IN ROLE castor_readers;
         GRANT USAGE ON SCHEMA castor_perm TO castor_base;
         GRANT SELECT ON castor_perm.perm_people TO castor_readers;
         GRANT UPDATE (name) ON castor_perm.perm_people TO \"castor ana\";
         GRANT SELECT ON castor_perm_closed.perm_closed TO \"castor ana\";
         GRANT SELECT ON castor_perm.perm_view TO PUBLIC;
         ALTER TABLE castor_perm.perm_mine OWNER TO \"castor ana\"",
    )
    .await;
    let mut limited = config(&url);
    limited.user = "castor ana".into();
    limited.password = Some("castor-secret".into());
    let limited = connect(&ConnectionConfig::Postgres(limited))
        .await
        .expect("connect");
    for (driver, current) in [(&admin, false), (&limited, true)] {
        let accounts = permissions::accounts(driver.as_ref(), true).await;
        let ana = permissions::find(&accounts, "castor ana");
        assert_eq!((ana.role, ana.current), (false, current));
        assert_eq!(ana.member_of, ["castor_readers"]);
        assert!(permissions::find(&accounts, "castor_readers").role);
        assert!(!format!("{accounts:?}").contains("SCRAM"));
        let ana = [
            "perm_people: SELECT, UPDATE (some columns)",
            "perm_mine: SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER, ALTER",
            "perm_view: SELECT",
            "perm_closed: ",
        ];
        permissions::can(driver.as_ref(), "castor ana", &ana).await;
        permissions::can(
            driver.as_ref(),
            "castor_readers",
            &["perm_people: SELECT", "perm_mine: "],
        )
        .await;
    }
    limited.close().await;
    permissions::run(
        admin.as_ref(),
        "DROP SCHEMA castor_perm, castor_perm_closed CASCADE",
    )
    .await;
    permissions::run(admin.as_ref(), clean).await;
}
