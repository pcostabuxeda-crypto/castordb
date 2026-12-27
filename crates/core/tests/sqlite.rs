//! End-to-end tests of the SQLite driver, the paged cursor, cancellation,
//! CSV/JSON export and the channel-based engine.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use castordb_core::engine::{self, Event, Request};
use castordb_core::export::{export, ExportFormat, ExportSummary};
use castordb_core::{
    connect, ColumnMeta, ConnectionConfig, DatabaseDriver, DbError, QueryOptions, TableKind, TableRef, Value,
};
use tokio::sync::Mutex;

const ROWS: i64 = 1234;

mod common;
#[path = "common/transaction.rs"]
mod transaction;
#[path = "common/transfer.rs"]
mod transfer;

#[tokio::test]
async fn read_only_blocks_writes_but_preserves_browsing() -> Result<(), DbError> {
    let fx = fixture().await;
    let config = ConnectionConfig::Sqlite {
        path: fx.path.clone(),
    };
    let driver = castordb_core::driver::connect_with_access(&config, true).await?;
    // Permission takes precedence over CSV validation and opening the path.
    let plan = castordb_core::import::ImportPlan {
        path: fx.path.with_extension("missing.csv"),
        options: castordb_core::import::Options {
            delimiter: b',',
            has_header: true,
            sheet: 0,
        },
        table: TableRef {
            name: "people".into(),
            schema: None,
        },
        create: false,
        columns: vec![],
    };
    assert!(matches!(
        castordb_core::import::import_file(driver.clone(), plan, Default::default(), |_| {}).await,
        Err(DbError::ReadOnly)
    ));
    let mut cursor = driver.execute("SELECT * FROM pragma_query_only".into(), QueryOptions::new(10));
    assert_eq!(
        cursor.next_page().await?.ok_or(DbError::NotConnected)?.rows[0][0],
        Value::Int(1)
    );
    common::exercise_read_only(driver.as_ref(), None).await
}

#[tokio::test]
async fn explain_preserves_rows_and_finds_indexes_and_subqueries() -> Result<(), DbError> {
    use castordb_core::plan::Access;
    let fx = fixture().await;
    let plan = fx
        .driver
        .explain("SELECT * FROM people WHERE id = (SELECT max(id) FROM people WHERE name LIKE 'A%')")
        .await?;
    assert!(plan.iter().any(|step| step.access == Access::Index));
    assert!(plan.iter().any(|step| step.depth == 1));
    let scan = fx.driver.explain("SELECT * FROM people").await?;
    assert_eq!(scan[0].access, Access::Scan);
    fx.driver.explain("DELETE FROM people WHERE id = 1").await?;
    assert!(fx.driver.explain("SELECT 1; DELETE FROM people").await.is_err());
    let mut cursor = fx
        .driver
        .execute("SELECT COUNT(*) FROM people".into(), QueryOptions::new(1));
    let page = cursor.next_page().await?.ok_or(DbError::NotConnected)?;
    assert_eq!(page.rows[0][0], Value::Int(ROWS));
    Ok(())
}

#[tokio::test]
async fn diagram_pairs_implicit_composite_keys_and_skips_views() {
    let fx = fixture().await;
    let sql = "CREATE TABLE Parent (a TEXT, b INT, PRIMARY KEY (b,a));
               CREATE TABLE child (x INT, y TEXT, FOREIGN KEY (x,y) REFERENCES parent);";
    let mut cursor = fx.driver.execute(sql.into(), QueryOptions::new(100));
    cursor.next_page().await.unwrap();
    let schema = fx.driver.schema().await.unwrap();
    assert_eq!(schema.tables.len(), 3);
    assert_eq!(schema.links.len(), 2);
    for link in &schema.links {
        let source = &schema.tables[link.from.table];
        let target = &schema.tables[link.to.table];
        assert_eq!(target.table.name, "Parent");
        let name = &source.columns[link.from.column].name;
        assert_eq!(
            target.columns[link.to.column].name,
            if name == "x" { "b" } else { "a" }
        );
    }
}

#[tokio::test]
async fn foreign_keys_lead_to_their_rows() -> Result<(), DbError> {
    let fx = fixture().await;
    common::exercise_references(fx.driver.as_ref(), None, None).await?;
    // A key with more columns than its parent's primary key is broken, so it is not followed.
    let sql = "CREATE TABLE broken (a INT, b INT, FOREIGN KEY (a, b) REFERENCES people);";
    let mut cursor = fx.driver.execute(sql.into(), QueryOptions::new(100));
    cursor.next_page().await?;
    let schema = fx.driver.schema().await?;
    let broken = TableRef {
        schema: None,
        name: "broken".into(),
    };
    assert!(schema
        .references(&broken, "a", |_| Some(Value::Int(1)))
        .is_empty());
    Ok(())
}

#[tokio::test]
async fn transactional_grid_edits() {
    let fx = fixture().await;
    common::exercise_edits(fx.driver.as_ref(), None).await;
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    driver: Arc<dyn DatabaseDriver>,
}

/// Creates a database with `people` (ROWS rows) and a view.
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("test.db");
    // An empty file is a valid, empty SQLite database.
    std::fs::File::create(&path).expect("create db file");

    let driver = connect(&ConnectionConfig::Sqlite { path: path.clone() })
        .await
        .expect("connect");
    let setup = format!(
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, avatar BLOB);
         CREATE VIEW top_people AS SELECT * FROM people WHERE score > 100;
         INSERT INTO people (id, name, score, avatar)
           WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < {ROWS})
           SELECT x, 'person ' || x, x * 0.5, CASE WHEN x = 1 THEN x'CAFE' END FROM seq;"
    );
    let mut cursor = driver.execute(setup, QueryOptions::new(100));
    let last = cursor.next_page().await.expect("setup").expect("page");
    assert!(last.done);
    assert_eq!(last.rows_affected, Some(ROWS as u64));

    Fixture {
        _dir: dir,
        path,
        driver,
    }
}

#[tokio::test]
async fn applying_edits_releases_a_paged_preview() {
    use castordb_core::edits::{Change, EditPlan, Fields};
    let fx = fixture().await;
    let table = TableRef {
        name: "people".into(),
        schema: None,
    };
    let columns = fx.driver.list_columns(&table).await.unwrap();
    let (handle, mut events) = engine::spawn(10);
    handle
        .send(Request::Connect(ConnectionConfig::Sqlite {
            path: fx.path.clone(),
        }))
        .unwrap();
    assert!(matches!(events.recv().await, Some(Event::Connected { .. })));
    handle
        .send(Request::Execute {
            id: 8,
            sql: table.preview_sql(),
        })
        .unwrap();
    let Some(Event::Page { page, .. }) = events.recv().await else {
        panic!("missing page")
    };
    assert!(!page.done);
    let fields = Fields::from([(1, Value::Text("edited".into()))]);
    let plan = EditPlan::new(
        fx.driver.kind(),
        &table,
        &columns,
        [Change::Update(&page.rows[0], &fields)],
    )
    .unwrap();
    handle
        .send(Request::ApplyEdits {
            id: 8,
            plan: Arc::new(plan),
        })
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap();
    assert!(
        matches!(
            event,
            Some(Event::EditsApplied {
                id: 8,
                result: Ok(())
            })
        ),
        "{event:?}"
    );
}

#[tokio::test]
async fn browse_filters_the_whole_table_before_paging() {
    use castordb_core::browse::{Browse, Operator, Sort};
    use castordb_core::DriverKind;
    let fx = fixture().await;
    let table = TableRef {
        name: "people".into(),
        schema: None,
    };
    let mut first = fx.driver.execute(table.preview_sql(), QueryOptions::new(500));
    let columns = first.next_page().await.unwrap().unwrap().columns;
    drop(first);
    let mut view = Browse {
        search: "PERSON 12".into(),
        column: Some(0),
        operator: Operator::Less,
        value: "1220".into(),
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        ..Browse::default()
    };
    let query = |v: &Browse| {
        fx.driver.execute(
            v.sql(&table, DriverKind::Sqlite, &columns).unwrap(),
            QueryOptions::new(2),
        )
    };
    let mut cursor = query(&view);
    let page = cursor.next_page().await.unwrap().unwrap();
    assert_eq!(page.rows[0][0], Value::Int(1219));
    assert!(!page.done);
    assert_eq!(
        cursor.next_page().await.unwrap().unwrap().rows[0][0],
        Value::Int(1217)
    );
    drop(cursor);
    for literal in ["%", "_", "x'); DROP TABLE people; --"] {
        view.search = literal.into();
        let empty = query(&view).next_page().await.unwrap().unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(empty.columns, columns);
    }
    view.search.clear();
    view.column = Some(3);
    view.operator = Operator::NotNull;
    let page = query(&view).next_page().await.unwrap().unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0][0], Value::Int(1));
}

#[tokio::test]
async fn missing_file_is_an_error_not_a_new_database() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nope.db");
    let result = connect(&ConnectionConfig::Sqlite { path: path.clone() }).await;
    assert!(matches!(result, Err(DbError::FileNotFound(_))));
    assert!(!path.exists());
}

#[tokio::test]
async fn introspection_lists_tables_and_columns() {
    let fx = fixture().await;

    let tables = fx.driver.list_tables().await.expect("tables");
    let names: Vec<_> = tables.iter().map(|t| (t.table.name.as_str(), t.kind)).collect();
    assert_eq!(
        names,
        [("people", TableKind::Table), ("top_people", TableKind::View)]
    );

    let table = TableRef {
        schema: None,
        name: "people".into(),
    };
    let columns = fx.driver.list_columns(&table).await.expect("columns");
    let summary: Vec<_> = columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable, c.primary_key))
        .collect();
    assert_eq!(
        summary,
        [
            ("id", "INTEGER", true, true),
            ("name", "TEXT", false, false),
            ("score", "REAL", true, false),
            ("avatar", "BLOB", true, false),
        ]
    );
}

#[tokio::test]
async fn formatted_sql_returns_the_same_rows() {
    let fx = fixture().await;
    common::formatting_keeps_results(
        fx.driver.as_ref(),
        &[
            "with recursive seq(x) as (select 1 union all select x+1 from seq where x<5), \
             doubled as (select x, x*2 as y from seq) select d.x, d.y, p.name, case when d.y>4 then 'big' \
             when d.y = 4 then 'four' else 'small' end as size, (select count(*) from people where id<=d.x) as n \
             from doubled d left join people p on p.id=d.x and p.score between 0 and 10 where d.x in (1,2,3,4) \
             or exists (select 1 from top_people t where t.id = d.x) order by d.x desc limit 3 offset 1",
            "select [name], `score`, x'CAFE' = avatar as cafe, -score, - -1, typeof(id) from people -- trailing\n\
             where id between 1 and 2 /* inline */ order by id",
            "select id, sum(score) over (partition by id % 3 order by id rows between unbounded preceding \
             and current row) as running from people where id < 7 order by id",
            "create table formatted_upsert (id integer primary key, label text not null default 'x;y', \
             check (length(label) > 0)); insert into formatted_upsert (id, label) values (1, 'a'), (2, 'b') \
             on conflict (id) do update set label = excluded.label; insert or ignore into formatted_upsert \
             values (1, 'c'); update formatted_upsert set label = label || '!' where id = 2; \
             select * from formatted_upsert order by id; drop table formatted_upsert",
        ],
    )
    .await;
}

#[tokio::test]
async fn results_arrive_in_pages() {
    let fx = fixture().await;
    let mut cursor = fx
        .driver
        .execute("SELECT * FROM people ORDER BY id".into(), QueryOptions::new(500));

    let mut sizes = Vec::new();
    let mut first_row = None;
    while let Some(page) = cursor.next_page().await.expect("page") {
        if first_row.is_none() {
            first_row = page.rows.first().cloned();
            let names: Vec<_> = page.columns.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["id", "name", "score", "avatar"]);
        }
        sizes.push(page.rows.len());
    }
    assert_eq!(sizes, [500, 500, 234]);
    assert_eq!(
        first_row,
        Some(vec![
            Value::Int(1),
            Value::Text("person 1".into()),
            Value::Float(0.5),
            Value::Bytes(vec![0xCA, 0xFE]),
        ])
    );
}

#[tokio::test]
async fn empty_result_still_has_columns() {
    let fx = fixture().await;
    let mut cursor = fx.driver.execute(
        "SELECT id, name FROM people WHERE id < 0".into(),
        QueryOptions::new(200),
    );
    let page = cursor.next_page().await.expect("page").expect("last page");
    assert!(page.done);
    assert!(page.rows.is_empty());
    let names: Vec<_> = page.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "name"]);
}

#[tokio::test]
async fn sql_errors_are_reported_through_the_cursor() {
    let fx = fixture().await;
    let mut cursor = fx
        .driver
        .execute("SELECT * FROM does_not_exist".into(), QueryOptions::new(200));
    let error = cursor.next_page().await.expect_err("must fail");
    assert!(error.to_string().contains("does_not_exist"), "{error}");
}

#[tokio::test]
async fn infinite_query_streams_and_can_be_cancelled() {
    let fx = fixture().await;
    // This query never ends: it only works because rows are streamed.
    let options = QueryOptions::new(200);
    let cancel = options.cancel.clone();
    let mut cursor = fx.driver.execute(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n".into(),
        options,
    );
    let first = cursor.next_page().await.expect("first page").expect("page");
    assert_eq!(first.rows.len(), 200);
    assert!(!first.done);

    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(5), cursor.next_page())
        .await
        .expect("cancellation must be prompt");
    assert!(matches!(result, Err(DbError::Cancelled)));
}

/// Exports `sql` with its first page already "loaded" in the grid and the rest
/// pending in the cursor, as the UI does. Returns the file text.
async fn export_people(fx: &Fixture, sql: &str, format: ExportFormat) -> String {
    let mut cursor = fx.driver.execute(sql.into(), QueryOptions::new(300));
    let first = cursor.next_page().await.expect("page").expect("page");
    let columns: Arc<[ColumnMeta]> = Arc::clone(&first.columns);
    let loaded = Arc::new(first.rows);

    let out = fx.path.with_file_name(format!("out.{}", format.extension()));
    let progress = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&progress);
    let summary = export(
        out.clone(),
        format,
        columns,
        loaded,
        Some(Arc::new(Mutex::new(cursor))),
        Default::default(),
        move |rows| seen.store(rows, Ordering::Relaxed),
    )
    .await
    .expect("export");
    assert_eq!(
        summary,
        ExportSummary {
            rows_written: ROWS as u64,
            cursor_drained: true,
            cells_truncated: 0,
        }
    );
    assert_eq!(progress.load(Ordering::Relaxed), ROWS as u64);
    std::fs::read_to_string(&out).expect("read export")
}

#[tokio::test]
async fn csv_export_writes_loaded_and_pending_rows() {
    let fx = fixture().await;
    let text = export_people(
        &fx,
        "SELECT id, name, avatar FROM people ORDER BY id",
        ExportFormat::Csv,
    )
    .await;

    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("id,name,avatar"));
    assert_eq!(lines.next(), Some("1,person 1,0xcafe"));
    assert_eq!(lines.next(), Some("2,person 2,"));
    assert_eq!(text.lines().count(), ROWS as usize + 1);
}

const PEOPLE_JSON_SQL: &str = "SELECT id, name, score, avatar, id = 1 AS first, id FROM people ORDER BY id";

#[tokio::test]
async fn json_export_keeps_types_and_nulls() {
    let fx = fixture().await;
    let text = export_people(&fx, PEOPLE_JSON_SQL, ExportFormat::Json).await;
    let rows: Vec<serde_json::Value> = serde_json::from_str(&text).expect("valid JSON array");
    assert_eq!(rows.len(), ROWS as usize);
    assert_eq!(
        rows[0],
        serde_json::json!({"id": 1, "name": "person 1", "score": 0.5, "avatar": "0xcafe", "first": 1, "id_2": 1})
    );
    assert_eq!(rows[1]["avatar"], serde_json::Value::Null);
    assert_eq!(rows[1]["score"], serde_json::json!(1.0));
}

#[tokio::test]
async fn json_lines_export_writes_one_object_per_line() {
    let fx = fixture().await;
    let text = export_people(&fx, PEOPLE_JSON_SQL, ExportFormat::JsonLines).await;
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid JSON line"))
        .collect();
    assert_eq!(rows.len(), ROWS as usize);
    assert_eq!(rows[1]["id"], serde_json::json!(2));
    assert_eq!(rows[1]["avatar"], serde_json::Value::Null);
}

#[tokio::test]
async fn empty_json_export_is_an_empty_array() {
    let dir = tempfile::tempdir().expect("temp dir");
    let out = dir.path().join("empty.json");
    let columns: Arc<[ColumnMeta]> = Arc::new([]);
    export(
        out.clone(),
        ExportFormat::Json,
        columns,
        Arc::new(Vec::new()),
        None,
        Default::default(),
        |_| {},
    )
    .await
    .expect("export");
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&out).expect("read")).expect("valid JSON");
    assert!(rows.is_empty());
}

#[tokio::test]
async fn engine_round_trip_over_channels() {
    let fx = fixture().await;
    let (handle, mut events) = engine::spawn(500);
    async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Event {
        tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("event in time")
            .expect("engine alive")
    }

    handle
        .send(Request::Connect(ConnectionConfig::Sqlite {
            path: fx.path.clone(),
        }))
        .expect("send");
    match next(&mut events).await {
        Event::Connected { tables, .. } => assert_eq!(tables.len(), 2),
        other => panic!("unexpected event: {other:?}"),
    }

    handle
        .send(Request::Execute {
            id: 7,
            sql: "SELECT * FROM people".into(),
        })
        .expect("send");
    match next(&mut events).await {
        Event::Page { id: 7, page } => {
            assert_eq!(page.rows.len(), 500);
            assert!(!page.done);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    handle.send(Request::FetchMore { id: 7 }).expect("send");
    match next(&mut events).await {
        Event::Page { id: 7, page } => assert_eq!(page.rows.len(), 500),
        other => panic!("unexpected event: {other:?}"),
    }

    handle.send(Request::Cancel { id: 7 }).expect("send");
    assert!(matches!(next(&mut events).await, Event::QueryCancelled { id: 7 }));
}

/// One query per editor tab: starting a second query must not stop the first.
#[tokio::test]
async fn engine_keeps_several_queries_open() {
    let fx = fixture().await;
    let (handle, mut events) = engine::spawn(100);
    async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Event {
        tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("event in time")
            .expect("engine alive")
    }
    let send = |request| handle.send(request).expect("send");

    send(Request::Connect(ConnectionConfig::Sqlite {
        path: fx.path.clone(),
    }));
    assert!(matches!(next(&mut events).await, Event::Connected { .. }));

    send(Request::Execute {
        id: 1,
        sql: "SELECT id FROM people ORDER BY id".into(),
    });
    send(Request::Execute {
        id: 2,
        sql: "SELECT name FROM people ORDER BY id DESC".into(),
    });
    let mut first_pages = 0;
    for _ in 0..2 {
        match next(&mut events).await {
            Event::Page { id: 1 | 2, page } => {
                assert_eq!(page.rows.len(), 100);
                first_pages += 1;
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(first_pages, 2);

    // Both cursors are still open: each can page further on its own.
    send(Request::FetchMore { id: 1 });
    match next(&mut events).await {
        Event::Page { id: 1, page } => assert_eq!(page.rows[0], vec![Value::Int(101)]),
        other => panic!("unexpected event: {other:?}"),
    }
    send(Request::FetchMore { id: 2 });
    match next(&mut events).await {
        Event::Page { id: 2, page } => {
            assert_eq!(page.rows[0], vec![Value::Text(format!("person {}", ROWS - 100))]);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // A released query is forgotten silently: fetching more does nothing,
    // and the other query is unaffected.
    send(Request::Release { id: 1 });
    send(Request::FetchMore { id: 1 });
    send(Request::FetchMore { id: 2 });
    match next(&mut events).await {
        Event::Page { id: 2, page } => assert_eq!(page.rows.len(), 100),
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn list_columns_includes_generated_columns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("generated.sqlite");
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.expect("connect");
    sqlx::query(
        "CREATE TABLE items (
            id INTEGER PRIMARY KEY,
            price INTEGER NOT NULL,
            qty INTEGER NOT NULL,
            total_virtual INTEGER GENERATED ALWAYS AS (price * qty) VIRTUAL,
            total_stored INTEGER GENERATED ALWAYS AS (price * qty) STORED
        )",
    )
    .execute(&pool)
    .await
    .expect("create table");
    pool.close().await;

    let driver = connect(&ConnectionConfig::Sqlite { path }).await.expect("driver");
    let table = TableRef {
        schema: None,
        name: "items".into(),
    };
    let listed: Vec<String> = driver
        .list_columns(&table)
        .await
        .expect("list_columns")
        .into_iter()
        .map(|col| col.name)
        .collect();
    assert_eq!(
        listed,
        vec!["id", "price", "qty", "total_virtual", "total_stored"]
    );
    let schema = driver.schema().await.expect("schema");
    let schema_cols: Vec<String> = schema
        .tables
        .iter()
        .find(|t| t.table == table)
        .expect("items in schema")
        .columns
        .iter()
        .map(|col| col.name.clone())
        .collect();
    assert_eq!(listed, schema_cols);
}

#[tokio::test]
async fn excel_and_parquet_export_keep_types_unicode_and_nulls() {
    let fx = fixture().await;
    let driver = &fx.driver;
    common::export_keeps_types(driver.as_ref(), "SELECT 1 AS id, 'Café ☕ 東京' AS name, 2.5 AS score, NULL AS missing, '=1+1' AS formula UNION ALL SELECT 2, 'second', -1.25, NULL, '@sum' ORDER BY id").await;
}

/// 150,000 rows stream through Excel and Parquet in pages without changing a value.
#[tokio::test]
async fn large_excel_and_parquet_exports_hold_every_row() {
    const LARGE: u64 = 150_000;
    let fx = fixture().await;
    let sql = format!(
        "WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < {LARGE})
         SELECT x AS id, 'row ' || x AS label, x * 0.25 AS share, CASE WHEN x % 3 = 0 THEN NULL ELSE x END AS sparse FROM seq"
    );
    for format in [ExportFormat::Xlsx, ExportFormat::Parquet] {
        let mut cursor = fx.driver.execute(sql.clone(), QueryOptions::new(500));
        let first = cursor.next_page().await.expect("page").expect("page");
        let out = fx.path.with_file_name(format!("large.{}", format.extension()));
        let summary = export(
            out.clone(),
            format,
            first.columns,
            Arc::new(first.rows),
            Some(Arc::new(Mutex::new(cursor))),
            Default::default(),
            |_| {},
        )
        .await
        .expect("export");
        assert_eq!(summary.rows_written, LARGE);
        if format == ExportFormat::Xlsx {
            let sheet = common::xlsx_part(&out, "xl/worksheets/sheet1.xml");
            assert_eq!(sheet.matches("<row ").count() as u64, LARGE + 1);
            assert!(sheet.contains(&format!("<autoFilter ref=\"A1:D{}\"/>", LARGE + 1)));
        } else {
            let file = std::fs::File::open(&out).expect("open");
            let reader = parquet::file::reader::SerializedFileReader::new(file).expect("parquet");
            let metadata = parquet::file::reader::FileReader::metadata(&reader);
            assert_eq!(metadata.file_metadata().num_rows() as u64, LARGE);
            assert!(
                metadata.num_row_groups() > 1,
                "rows must be flushed in bounded row groups"
            );
        }
    }
}

#[tokio::test]
async fn query_parameters_keep_their_values() {
    common::parameters_keep_values(fixture().await.driver.as_ref()).await;
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let fx = fixture().await;
    let structure = common::exercise_structure(
        fx.driver.as_ref(),
        None,
        "",
        Some((
            "CREATE TRIGGER st_log AFTER UPDATE OF name ON {s} BEGIN SELECT 1; SELECT 2; END",
            "AFTER UPDATE OF name",
        )),
    )
    .await?;
    assert!(!structure.rebuilt);
    assert!(structure.sql.contains("DEFAULT 'it''s'"), "{}", structure.sql);
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() {
    let fx = fixture().await;
    let copy = TableRef {
        schema: None,
        name: "co\"py".into(),
    };
    common::inserts_rebuild_a_table(
        fx.driver.as_ref(),
        "CREATE TABLE source (id INTEGER PRIMARY KEY, \"na\"\"me\" TEXT, score REAL, raw BLOB, big INTEGER);
         CREATE TABLE \"co\"\"py\" AS SELECT * FROM source;
         INSERT INTO source VALUES (1, 'O''Neil \\ ☕', 0.1, x'00ff', -9223372036854775807 - 1),
           (2, NULL, NULL, NULL, NULL), (3, '', 9e999, x'', 7), (4, '12', 1e300, 'text in a blob column', 0);
         INSERT INTO source SELECT n, 'row ' || n || char(10) || ';', n / 7.0, NULL, n
           FROM (WITH RECURSIVE r(n) AS (SELECT 5 UNION ALL SELECT n + 1 FROM r WHERE n < 1200) SELECT n FROM r);",
        copy,
    )
    .await;
}

#[tokio::test]
async fn transactions() {
    let fx = fixture().await;
    transaction::exercise(ConnectionConfig::Sqlite {
        path: fx.path.clone(),
    })
    .await;
}

#[tokio::test]
async fn a_backup_can_be_run_again() -> Result<(), DbError> {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = ConnectionConfig::Sqlite {
        path: dir.path().join("backup.db"),
    };
    std::fs::File::create(dir.path().join("backup.db"))?;
    let driver = connect(&config).await?;
    let script = common::a_backup_can_be_run_again(
        driver.as_ref(),
        &[],
        [
            "CREATE TABLE \"a child\" (id INTEGER PRIMARY KEY AUTOINCREMENT, parent INT REFERENCES parent (id),
               twice INT GENERATED ALWAYS AS (id * 2) STORED, note TEXT) -- a comment
             ;
             CREATE TABLE parent (id INTEGER PRIMARY KEY, next INT REFERENCES parent (id),
               child INT REFERENCES \"a child\" (id), raw BLOB);
             CREATE INDEX notes ON \"a child\" (note) WHERE note <> 'x';
             CREATE VIEW a_view AS SELECT * FROM z_view -- the other one
             ;
             CREATE VIEW z_view AS SELECT note FROM \"a child\";
             CREATE VIRTUAL TABLE words USING fts5(body);
             INSERT INTO words VALUES ('beaver; dam');
             INSERT INTO parent (id, raw) SELECT value, x'00ff' FROM generate_series(1, 1500);
             INSERT INTO \"a child\" (id, parent, note) VALUES (7, 2, 'it''s :one'), (9, NULL, NULL);
             UPDATE parent SET next = id + 1, child = 7 WHERE id < 1500;
             CREATE TRIGGER log AFTER INSERT ON \"a child\" BEGIN
               UPDATE parent SET raw = NULL; SELECT 1; END;"
                .replace(
                    "SELECT value, x'00ff' FROM generate_series(1, 1500)",
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500) SELECT i, x'00ff' FROM n",
                )
                .as_str(),
            "PRAGMA foreign_keys = OFF; DROP VIEW a_view; DROP VIEW z_view; DROP TABLE words;
             DROP TABLE \"a child\"; DROP TABLE parent; PRAGMA foreign_keys = ON",
            "INSERT INTO \"a child\" (note) VALUES ('next')",
        ],
    )
    .await;
    assert!(!script.contains("words_data"), "{script}");
    Ok(())
}

#[tokio::test]
async fn a_failed_script_leaves_no_transaction() -> Result<(), DbError> {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("failed.db");
    std::fs::File::create(&path)?;
    let driver = connect(&ConnectionConfig::Sqlite { path }).await?;
    let sql = "CREATE TABLE people (id INTEGER); INSERT INTO people VALUES (1)";
    let mut cursor = driver.execute(sql.into(), QueryOptions::new(1));
    while cursor.next_page().await?.is_some() {}
    common::a_failed_script_leaves_no_transaction(driver.as_ref(), "BEGIN", "people").await;
    Ok(())
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() -> Result<(), DbError> {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("design.db");
    std::fs::File::create(&path)?;
    let driver = connect(&ConnectionConfig::Sqlite { path }).await?;
    common::a_design_creates_and_changes_a_table(driver.as_ref(), None, ["TEXT", "INTEGER", "VARCHAR(50)"])
        .await;
    Ok(())
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() -> Result<(), DbError> {
    let dir = tempfile::tempdir()?;
    let config = |name: &str| -> Result<ConnectionConfig, DbError> {
        let path = dir.path().join(name);
        std::fs::write(&path, "")?;
        Ok(ConnectionConfig::Sqlite { path })
    };
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id INTEGER PRIMARY KEY, code VARCHAR(2), price DECIMAL(4, 1), flag BOOLEAN,
                 at DATETIME, raw BLOB, ratio REAL, untyped);;
               INSERT INTO castor_copy_own VALUES (1, 'longer', 12345.678, 1, '2026-01-02T03:04:05', x'00ff', 0.1, 'x'),
                 (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL)";
    transfer::exercise(
        config("a.db")?,
        None,
        [drop, own],
        Some((config("b.db")?, None, drop)),
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() -> Result<(), DbError> {
    let dir = tempfile::tempdir()?;
    let config = |name: &str| -> Result<ConnectionConfig, DbError> {
        let path = dir.path().join(name);
        std::fs::write(&path, "")?;
        Ok(ConnectionConfig::Sqlite { path })
    };
    transfer::match_structures(config("a.db")?, config("b.db")?).await;

    let new = "CREATE TABLE \"the places\" (id INTEGER PRIMARY KEY AUTOINCREMENT, code TEXT UNIQUE);;
        CREATE TABLE many (id INTEGER PRIMARY KEY, price REAL, twice REAL AS (price * 2),
          place INTEGER REFERENCES \"the places\" (id) ON DELETE CASCADE, other INTEGER, needed TEXT NOT NULL,
          FOREIGN KEY (other) REFERENCES \"the places\" (id));;
        CREATE TRIGGER made AFTER INSERT ON \"the places\" BEGIN UPDATE many SET price = 0; DELETE FROM many WHERE id = 7; END";
    let there = "CREATE TABLE many (id INTEGER PRIMARY KEY, price TEXT);; INSERT INTO many VALUES (1, '2')";
    let hand = [
        "many.price: it should be REAL",
        "many.needed: it is added without NOT NULL",
        "ADD COLUMN \"twice\" REAL AS (price * 2);",
        "\"place\" INTEGER REFERENCES \"the places\" (id) ON DELETE CASCADE;",
        "\"other\" INTEGER REFERENCES \"the places\" (\"id\");",
        "CREATE TRIGGER made",
    ];
    transfer::match_own(config("c.db")?, config("d.db")?, [new, there], &hand).await;
    Ok(())
}

#[tokio::test]
async fn invented_rows_fit_their_tables() -> Result<(), DbError> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.db");
    std::fs::write(&path, "")?;
    transfer::invent(ConnectionConfig::Sqlite { path }).await;
    Ok(())
}

#[tokio::test]
async fn a_script_returns_every_result() {
    let fx = fixture().await;
    let change = "UPDATE people SET score = 1";
    common::a_script_returns_every_result(fx.driver.as_ref(), "people", change).await;

    // A long result does not hold back the statement after it.
    let long =
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10001) SELECT i FROM n";
    let sql = format!("{long}; SELECT 2");
    let mut cursor = fx.driver.execute(sql, QueryOptions::new(10));
    let page = cursor.next_page().await.expect("page").expect("first");
    assert!(page.cut && page.complete && page.rows.len() == castordb_core::KEPT_ROWS);
    let page = cursor.next_page().await.expect("page").expect("second");
    assert!(page.done && page.result == 1);
}

#[tokio::test]
async fn engine_sends_every_result_and_exports_one() {
    let fx = fixture().await;
    let (handle, mut events) = engine::spawn(10);
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("event in time")
            .expect("engine alive")
    };
    let send = |request| handle.send(request).expect("send");
    let path = fx.path.clone();
    send(Request::Connect(ConnectionConfig::Sqlite { path }));
    assert!(matches!(next().await, Event::Connected { .. }));

    let sql = "SELECT 1 AS a; SELECT 2 AS b; SELECT id FROM people ORDER BY id".into();
    send(Request::Execute { id: 1, sql });
    let mut pages = Vec::new();
    for _ in 0..3 {
        match next().await {
            Event::Page { id: 1, page } => pages.push(page),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(
        pages.iter().map(|page| page.result).collect::<Vec<_>>(),
        [0, 1, 2]
    );

    // Exporting the first result leaves the last one open.
    let csv = fx.path.with_extension("csv");
    send(Request::Export {
        id: 1,
        rest: false,
        path: csv.clone(),
        output: castordb_core::ExportFormat::Csv.into(),
        columns: Arc::clone(&pages[0].columns),
        loaded: Arc::new(pages[0].rows.clone()),
    });
    loop {
        match next().await {
            Event::ExportProgress { .. } => {}
            Event::ExportFinished {
                rows_written,
                cursor_drained,
                ..
            } => {
                assert!(rows_written == 1 && !cursor_drained);
                break;
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    let text = std::fs::read_to_string(csv).expect("csv");
    assert_eq!(text.lines().collect::<Vec<_>>(), ["a", "1"]);
    send(Request::FetchMore { id: 1 });
    match next().await {
        Event::Page { id: 1, page } => assert_eq!(page.rows[0], [Value::Int(11)]),
        other => panic!("unexpected event: {other:?}"),
    }
}
