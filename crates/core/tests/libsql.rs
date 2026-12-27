//! End-to-end tests of the libSQL driver, the one for Turso.
//!
//! Most need a server and are skipped unless `CASTORDB_LIBSQL_URL` is set, e.g.:
//!
//! ```sh
//! docker run -d --name castordb-libsql -p 127.0.0.1:18080:8080 ghcr.io/tursodatabase/libsql-server:latest
//! CASTORDB_LIBSQL_URL=http://127.0.0.1:18080 cargo test -p castordb-core --test libsql
//! ```
//!
//! Each test starts by dropping every table of that database. They run one at
//! a time, because a server without namespaces has a single database.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::driver::connect_with_access;
use castordb_core::{
    connect, ConnectionConfig, DatabaseDriver, DbError, DriverKind, LibSqlConfig, Page, QueryOptions,
    TableKind, TableRef, Value,
};
use tokio::sync::{Mutex, MutexGuard};

const ROWS: i64 = 1234;

mod common;
#[path = "common/transfer.rs"]
mod transfer;

static DATABASE: Mutex<()> = Mutex::const_new(());

struct Fixture {
    config: ConnectionConfig,
    driver: Arc<dyn DatabaseDriver>,
    _alone: MutexGuard<'static, ()>,
}

/// An empty database with `people` (ROWS rows) and a view, as in the SQLite tests.
async fn fixture() -> Result<Option<Fixture>, DbError> {
    let url = std::env::var("CASTORDB_LIBSQL_URL").unwrap_or_default();
    if url.is_empty() {
        eprintln!("skipped: set CASTORDB_LIBSQL_URL to run libSQL tests");
        return Ok(None);
    }
    let alone = DATABASE.lock().await;
    let config = ConnectionConfig::LibSql(LibSqlConfig::from_url(&url)?);
    let driver = connect(&config).await?;
    let mut script = String::from("PRAGMA foreign_keys = OFF;");
    for info in driver.list_tables().await? {
        let kind = match info.kind {
            TableKind::View => "VIEW",
            _ => "TABLE",
        };
        script.push_str(&format!(
            "DROP {kind} {};",
            info.table.sql_name_for(DriverKind::LibSql)
        ));
    }
    script.push_str(&format!(
        "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, avatar BLOB);
         CREATE VIEW top_people AS SELECT * FROM people WHERE score > 100;
         WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < {ROWS})
         INSERT INTO people SELECT n, 'person ' || n, n / 2.0, x'CAFE' FROM seq;"
    ));
    let pages = run_all(&driver, &script, 100).await?;
    assert_eq!(pages[0].rows_affected, Some(ROWS as u64));
    Ok(Some(Fixture {
        config,
        driver,
        _alone: alone,
    }))
}

macro_rules! require_libsql {
    () => {
        match fixture().await? {
            Some(fixture) => fixture,
            None => return Ok(()),
        }
    };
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

async fn one(driver: &Arc<dyn DatabaseDriver>, sql: &str) -> Result<Value, DbError> {
    let pages = run_all(driver, sql, 10).await?;
    Ok(pages[0].rows[0][0].clone())
}

fn table(name: &str) -> TableRef {
    TableRef {
        schema: None,
        name: name.into(),
    }
}

#[tokio::test]
async fn introspection_lists_tables_views_and_columns() -> Result<(), DbError> {
    let fx = require_libsql!();
    let tables = fx.driver.list_tables().await?;
    let names: Vec<_> = tables.iter().map(|t| (t.table.name.as_str(), t.kind)).collect();
    assert_eq!(
        names,
        [("people", TableKind::Table), ("top_people", TableKind::View)]
    );
    let columns = fx.driver.list_columns(&table("people")).await?;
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
    let schema = fx.driver.schema().await?;
    assert_eq!(schema.tables.len(), 1);
    assert_eq!(schema.tables[0].columns, columns);
    Ok(())
}

#[tokio::test]
async fn results_arrive_in_pages_with_their_types() -> Result<(), DbError> {
    let fx = require_libsql!();
    let pages = run_all(&fx.driver, "SELECT * FROM people ORDER BY id", 500).await?;
    let sizes: Vec<_> = pages.iter().map(|page| page.rows.len()).collect();
    assert_eq!(sizes, [500, 500, 234]);
    let types: Vec<_> = pages[0].columns.iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(types, ["INTEGER", "TEXT", "REAL", "BLOB"]);
    assert_eq!(
        pages[0].rows[0],
        [
            Value::Int(1),
            Value::Text("person 1".into()),
            Value::Float(0.5),
            Value::Bytes(vec![0xCA, 0xFE]),
        ]
    );
    let empty = run_all(&fx.driver, "SELECT id, name FROM people WHERE id < 0", 10).await?;
    assert!(empty[0].done && empty[0].rows.is_empty());
    assert_eq!(empty[0].columns.len(), 2);
    let edges = "SELECT -9223372036854775807 - 1, 'a' || char(10, 34, 92, 9731, 0) || 'z', NULL, 9e999, 1e300, zeroblob(0)";
    assert_eq!(
        run_all(&fx.driver, edges, 10).await?[0].rows[0],
        [
            Value::Int(i64::MIN),
            Value::Text("a\n\"\\☃\0z".into()),
            Value::Null,
            Value::Text("±Infinity".into()),
            Value::Float(1e300),
            Value::Bytes(Vec::new()),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_result_larger_than_a_reply_streams() -> Result<(), DbError> {
    let fx = require_libsql!();
    // The server limits a normal reply to 10 MB.
    let sql = "SELECT a.id, hex(randomblob(5000)) FROM people a JOIN (SELECT 1 UNION ALL SELECT 2)";
    let mut cursor = fx.driver.execute(sql.into(), QueryOptions::new(500));
    let first = cursor.next_page().await?.ok_or(DbError::NotConnected)?;
    assert_eq!(first.rows.len(), 500);
    // The app can write while the rest of the result waits.
    run_all(&fx.driver, "INSERT INTO people (name) VALUES ('new')", 10).await?;
    let mut rows = first.rows.len();
    while let Some(page) = cursor.next_page().await? {
        rows += page.rows.len();
    }
    assert_eq!(rows as i64, ROWS * 2);
    Ok(())
}

#[tokio::test]
async fn scripts_keep_their_session_and_their_triggers() -> Result<(), DbError> {
    let fx = require_libsql!();
    let script = "CREATE TABLE log (id INTEGER PRIMARY KEY, body TEXT);
        CREATE TRIGGER watch AFTER INSERT ON people BEGIN
            INSERT INTO log (body) VALUES ('new; ' || NEW.name);
            UPDATE log SET body = CASE WHEN body = '' THEN 'x' ELSE body END;
        END;
        BEGIN; INSERT INTO people (name) VALUES ('undone'); ROLLBACK;
        BEGIN; INSERT INTO people (name) VALUES ('kept'); COMMIT;
        SELECT body FROM log; SELECT 'second result'";
    let pages = run_all(&fx.driver, script, 10).await?;
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].rows, [[Value::Text("new; kept".into())]]);
    assert_eq!(pages[1].rows, [[Value::Text("second result".into())]]);

    // Statements before an error stay, as in a local file.
    let script = "INSERT INTO log (body) VALUES ('first'); INSERT INTO nowhere VALUES (1); DELETE FROM log";
    let error = run_all(&fx.driver, script, 10).await.expect_err("no such table");
    assert_eq!(error.to_string(), "no such table: nowhere");
    assert_eq!(one(&fx.driver, "SELECT count(*) FROM log").await?, Value::Int(2));

    // A transaction left open ends with its script and blocks nobody.
    run_all(&fx.driver, "BEGIN IMMEDIATE; DELETE FROM log", 10).await?;
    let began = Instant::now();
    run_all(&fx.driver, "INSERT INTO log (body) VALUES ('third')", 10).await?;
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    assert_eq!(one(&fx.driver, "SELECT count(*) FROM log").await?, Value::Int(3));
    assert!(run_all(&fx.driver, "-- nothing", 10).await?[0].columns.is_empty());
    Ok(())
}

#[tokio::test]
async fn read_only_blocks_writes_but_preserves_browsing() -> Result<(), DbError> {
    let fx = require_libsql!();
    let driver = connect_with_access(&fx.config, true).await?;
    common::exercise_read_only(driver.as_ref(), None).await?;
    let sneaky = "WITH x AS (SELECT 1) INSERT INTO people (name) VALUES ('x')";
    let error = run_all(&driver, sneaky, 10).await.expect_err("a write");
    assert!(matches!(error, DbError::ReadOnly), "{error}");
    Ok(())
}

#[tokio::test]
async fn transactional_grid_edits() -> Result<(), DbError> {
    let fx = require_libsql!();
    common::exercise_edits(fx.driver.as_ref(), None).await;
    Ok(())
}

#[tokio::test]
async fn browse_filters_and_plans_follow_sqlite() -> Result<(), DbError> {
    use castordb_core::browse::{Browse, Operator, Sort};
    use castordb_core::plan::Access;
    let fx = require_libsql!();
    let columns = run_all(&fx.driver, "SELECT * FROM people LIMIT 0", 10).await?[0]
        .columns
        .clone();
    let browse = Browse {
        search: "PERSON 12".into(),
        column: Some(0),
        operator: Operator::Greater,
        value: "100".into(),
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        ..Browse::default()
    };
    let sql = browse
        .sql(&table("people"), DriverKind::LibSql, &columns)
        .expect("a filter");
    let pages = run_all(&fx.driver, &sql, 500).await?;
    // 120 to 129 and 1200 to 1234.
    assert_eq!(pages[0].rows.len(), 45, "{sql}");
    assert_eq!(pages[0].rows[0][0], Value::Int(ROWS));

    let plan = fx
        .driver
        .explain("SELECT * FROM people WHERE id = (SELECT max(id) FROM people WHERE name LIKE 'A%')")
        .await?;
    assert!(plan.iter().any(|step| step.access == Access::Index), "{plan:?}");
    fx.driver.explain("DELETE FROM people").await?;
    assert!(fx.driver.explain("SELECT 1; DELETE FROM people").await.is_err());
    assert_eq!(
        one(&fx.driver, "SELECT count(*) FROM people").await?,
        Value::Int(ROWS)
    );
    Ok(())
}

#[tokio::test]
async fn schemas_match_a_local_file() -> Result<(), DbError> {
    use castordb_core::schema::compare::compare;
    let fx = require_libsql!();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("local.db");
    std::fs::write(&path, "")?;
    let local = connect(&ConnectionConfig::Sqlite { path }).await?;
    let sql = "CREATE TABLE People (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, extra BLOB)";
    run_all(&local, sql, 10).await?;
    let changes = compare(
        (&local.schema().await?, DriverKind::Sqlite),
        (&fx.driver.schema().await?, DriverKind::LibSql),
    );
    let columns: Vec<_> = changes.iter().map(|change| change.column.as_deref()).collect();
    assert_eq!(columns, [Some("avatar"), Some("extra")], "{changes:?}");
    Ok(())
}

#[tokio::test]
async fn cancelling_stops_the_query_on_the_server() -> Result<(), DbError> {
    let fx = require_libsql!();
    let endless = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n)";
    for select in ["SELECT x FROM n", "SELECT count(*) FROM n"] {
        let options = QueryOptions::new(200);
        let cancel = options.cancel.clone();
        let mut cursor = fx.driver.execute(format!("{endless} {select}"), options);
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
        let began = Instant::now();
        assert!(matches!(cursor.next_page().await, Err(DbError::Cancelled)));
        assert!(began.elapsed() < Duration::from_secs(1));
    }
    // A cancelled write is undone and leaves the database free for others.
    let options = QueryOptions::new(10);
    let cancel = options.cancel.clone();
    let mut cursor = fx.driver.execute(
        format!("INSERT INTO people (name) {endless} SELECT x FROM n"),
        options,
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    cancel.cancel();
    assert!(matches!(cursor.next_page().await, Err(DbError::Cancelled)));
    let began = Instant::now();
    run_all(&fx.driver, "DELETE FROM people WHERE id = 1", 10).await?;
    assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
    assert_eq!(
        one(&fx.driver, "SELECT count(*) FROM people").await?,
        Value::Int(ROWS - 1)
    );
    Ok(())
}

#[tokio::test]
async fn csv_import_inserts_rows_and_rolls_back_on_error() -> Result<(), DbError> {
    use castordb_core::import::{self, ColumnType, ImportColumn, ImportPlan};
    let fx = require_libsql!();
    let run =
        |plan: ImportPlan| import::import_file(Arc::clone(&fx.driver), plan, Default::default(), |_| {});
    let dir = tempfile::tempdir()?;
    let csv = dir.path().join("people.csv");
    let mut body = String::from("id,name,score,active,born\n");
    for n in 1..=ROWS {
        body.push_str(&format!(
            "{n},\"person \"\"{n}\"\" ☕\",{n}.5,{},2000-01-01\n",
            n % 2 == 0
        ));
    }
    std::fs::write(&csv, &body)?;
    let preview = import::preview(&csv, None)?;
    let plan = ImportPlan {
        path: csv.clone(),
        options: preview.options,
        table: table("Imported people"),
        create: true,
        columns: (0..preview.headers.len())
            .map(|source| ImportColumn {
                source,
                name: preview.headers[source].clone(),
                kind: preview.types[source],
            })
            .collect(),
    };
    assert_eq!(run(plan.clone()).await?, ROWS as u64);
    let sql =
        "SELECT count(*), sum(active), min(name), max(score), min(typeof(born)) FROM \"Imported people\"";
    assert_eq!(
        run_all(&fx.driver, sql, 10).await?[0].rows[0],
        [
            Value::Int(ROWS),
            Value::Int(ROWS / 2),
            Value::Text("person \"1\" ☕".into()),
            Value::Float(1234.5),
            Value::Text("text".into()),
        ]
    );

    // The last row of the file breaks a rule of the table.
    let sql = "CREATE TABLE strict_people (id INTEGER PRIMARY KEY CHECK (id < 5000), name TEXT)";
    run_all(&fx.driver, sql, 10).await?;
    std::fs::write(&csv, format!("{body}5000,late,1,true,2000-01-01\n"))?;
    let strict = ImportPlan {
        table: table("strict_people"),
        create: false,
        columns: plan.columns[..2].to_vec(),
        ..plan.clone()
    };
    let error = run(strict).await.expect_err("check violation");
    assert!(error.to_string().contains("CHECK"), "{error}");
    let count = one(&fx.driver, "SELECT count(*) FROM strict_people").await?;
    assert_eq!(count, Value::Int(0));

    // A failed import does not leave its new table behind.
    let failed = ImportPlan {
        table: table("half"),
        columns: vec![ImportColumn {
            source: 1,
            name: "points".into(),
            kind: ColumnType::Integer,
        }],
        ..plan
    };
    assert!(run(failed).await.is_err());
    let tables = fx.driver.list_tables().await?;
    assert!(!tables.iter().any(|info| info.table.name == "half"));
    Ok(())
}

#[tokio::test]
async fn foreign_keys_lead_to_their_rows() -> Result<(), DbError> {
    let fx = require_libsql!();
    common::exercise_references(fx.driver.as_ref(), None, None).await
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let fx = require_libsql!();
    let trigger = "CREATE TRIGGER st_trigger AFTER UPDATE ON {s} BEGIN DELETE FROM {s} WHERE id < 0; END";
    common::exercise_structure(fx.driver.as_ref(), None, "", Some((trigger, "AFTER UPDATE")))
        .await
        .map(drop)
}

#[tokio::test]
async fn exports_and_formatted_queries_keep_their_values() -> Result<(), DbError> {
    let fx = require_libsql!();
    common::export_keeps_types(
        fx.driver.as_ref(),
        "SELECT 1 AS id, 'Café ☕ 東京' AS name, 2.5 AS score, NULL AS missing, '=1+1' AS formula
         UNION ALL SELECT 2, 'second', -1.25, NULL, '@sum'",
    )
    .await;
    common::parameters_keep_values(fx.driver.as_ref()).await;
    common::formatting_keeps_results(
        fx.driver.as_ref(),
        &[
            "select [name], `score`, x'CAFE' = avatar as cafe, - -1 from people -- trailing\n\
             where id between 1 and 2 /* inline */ order by id",
            "create table f (id integer primary key, label text default 'x;y'); create trigger g after insert \
             on f begin update f set label = label || '!'; end; insert into f (id) values (1), (2); \
             select * from f order by id; drop table f",
        ],
    )
    .await;
    common::inserts_rebuild_a_table(
        fx.driver.as_ref(),
        "CREATE TABLE source (id INTEGER, body TEXT, number REAL, data BLOB);
         CREATE TABLE copy (id INTEGER, body TEXT, number REAL, data BLOB);
         INSERT INTO source VALUES (1, 'it''s; \\ ' || char(10) || '☕', 0.1, x'00FF'), (2, NULL, -1e300, x''),
             (-9223372036854775807, '', 3.0, NULL)",
        table("copy"),
    )
    .await;
    Ok(())
}

/// Answers every request with `status` and `body`, and returns what it was asked.
async fn fake_server(status: &str, body: &str) -> Result<(u16, Arc<Mutex<String>>), DbError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let asked = Arc::new(Mutex::new(String::new()));
    let log = Arc::clone(&asked);
    let reply = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = vec![0; 4096];
            let read = socket.read(&mut request).await.unwrap_or(0);
            log.lock()
                .await
                .push_str(&String::from_utf8_lossy(&request[..read]));
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    Ok((port, asked))
}

#[tokio::test]
async fn connection_problems_are_explained() -> Result<(), DbError> {
    for (status, body, expected) in [
        (
            "401 Unauthorized",
            r#"{"error":"Unauthorized: `The JWT is invalid`"}"#,
            "did not accept the auth token. Unauthorized: `The JWT is invalid`",
        ),
        ("404 Not Found", "", "The server answered 404 Not Found."),
        ("200 OK", "<html>hello</html>", "Is it a libSQL server?"),
    ] {
        let (port, asked) = fake_server(status, body).await?;
        let url = format!("http://127.0.0.1:{port}?authToken=s3cret");
        let config = ConnectionConfig::LibSql(LibSqlConfig::from_url(&url)?);
        let Err(error) = connect(&config).await else {
            panic!("connected to a fake server")
        };
        let error = error.to_string();
        assert!(error.contains(expected) && !error.contains("s3cret"), "{error}");
        let asked = asked.lock().await.to_lowercase();
        assert!(asked.contains("authorization: bearer s3cret"), "{asked}");
    }
    // A plain HTTP server where TLS is expected.
    let (port, _) = fake_server("400 Bad Request", "").await?;
    let url = format!("libsql://127.0.0.1:{port}?sslmode=require");
    let Err(error) = connect(&ConnectionConfig::LibSql(LibSqlConfig::from_url(&url)?)).await else {
        panic!("connected without TLS")
    };
    assert!(error.to_string().contains("set SSL to disable"), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_backup_can_be_run_again() -> Result<(), DbError> {
    let fx = require_libsql!();
    common::a_backup_can_be_run_again(
        fx.driver.as_ref(),
        &[],
        [
            "CREATE TABLE a_child (id INTEGER PRIMARY KEY, parent INT REFERENCES parent (id), note TEXT);
             CREATE TABLE parent (id INTEGER PRIMARY KEY, next INT REFERENCES parent (id), raw BLOB);
             CREATE INDEX notes ON a_child (note);
             CREATE VIEW a_view AS SELECT * FROM z_view; CREATE VIEW z_view AS SELECT note FROM a_child;
             INSERT INTO parent VALUES (2, NULL, x'00ff'), (1, 2, NULL); INSERT INTO a_child VALUES (7, 2, 'it''s; :one');
             CREATE TRIGGER wipe AFTER INSERT ON a_child BEGIN UPDATE parent SET raw = NULL; SELECT 1; END;",
            "PRAGMA foreign_keys = OFF; DROP VIEW IF EXISTS top_people; DROP TABLE IF EXISTS people;
             DROP VIEW a_view; DROP VIEW z_view; DROP TABLE a_child; DROP TABLE parent",
            "INSERT INTO a_child (note) VALUES ('next')",
        ],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_failed_script_leaves_no_transaction() -> Result<(), DbError> {
    let fx = require_libsql!();
    common::a_failed_script_leaves_no_transaction(fx.driver.as_ref(), "BEGIN", "people").await;
    Ok(())
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() -> Result<(), DbError> {
    let fx = require_libsql!();
    common::a_design_creates_and_changes_a_table(
        fx.driver.as_ref(),
        None,
        ["TEXT", "INTEGER", "VARCHAR(50)"],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() -> Result<(), DbError> {
    let fx = require_libsql!();
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id INTEGER PRIMARY KEY, raw BLOB, untyped);;
               INSERT INTO castor_copy_own VALUES (1, x'00ff', 'x'), (2, NULL, NULL)";
    transfer::exercise(fx.config.clone(), None, [drop, own], None).await;
    Ok(())
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() -> Result<(), DbError> {
    let fx = require_libsql!();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.db");
    std::fs::write(&path, "")?;
    transfer::match_structures(ConnectionConfig::Sqlite { path }, fx.config.clone()).await;
    Ok(())
}

#[tokio::test]
async fn invented_rows_fit_their_tables() -> Result<(), DbError> {
    let fx = require_libsql!();
    transfer::invent(fx.config.clone()).await;
    Ok(())
}

#[tokio::test]
async fn a_script_returns_every_result() -> Result<(), DbError> {
    let fx = require_libsql!();
    let change = "UPDATE people SET score = 1";
    common::a_script_returns_every_result(fx.driver.as_ref(), "people", change).await;
    Ok(())
}
