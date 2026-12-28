//! End-to-end tests of the Oracle driver.
//!
//! They need a server and are skipped unless `CASTORDB_ORACLE_URL` is set, e.g.:
//!
//! ```sh
//! docker run -d --name castordb-oracle -e ORACLE_PWD=castordb -p 127.0.0.1:11521:1521 \
//!     container-registry.oracle.com/database/free:latest-lite
//! CASTORDB_ORACLE_URL=oracle://system:castordb@127.0.0.1:11521/FREEPDB1 cargo test --workspace
//! ```
//!
//! The login must be able to create users: each test works in its own schema,
//! so tests can run in parallel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::{
    connect, ConnectionConfig, DatabaseDriver, DbError, DriverKind, OracleConfig, Page, QueryOptions,
    TableKind, TableRef, Value,
};

const ROWS: i64 = 1234;
const PASSWORD: &str = "Castor_db1";

mod common;
#[path = "common/permissions.rs"]
mod permissions;
#[path = "common/routines.rs"]
mod routines;
#[path = "common/transaction.rs"]
mod transaction;
#[path = "common/transfer.rs"]
mod transfer;

fn oracle_url() -> Option<String> {
    std::env::var("CASTORDB_ORACLE_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

/// Returns the server URL, or skips the test when none is configured.
macro_rules! require_oracle {
    () => {
        match oracle_url() {
            Some(url) => url,
            None => {
                eprintln!("skipped: set CASTORDB_ORACLE_URL to run Oracle tests");
                return Ok(());
            }
        }
    };
}

fn admin(url: &str) -> OracleConfig {
    OracleConfig::from_url(url).expect("CASTORDB_ORACLE_URL must be a valid oracle:// URL")
}

fn user(url: &str, name: &str) -> ConnectionConfig {
    let mut config = admin(url);
    config.user = name.into();
    config.password = Some(PASSWORD.into());
    ConnectionConfig::Oracle(config)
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

/// The first value of a query.
async fn one(driver: &Arc<dyn DatabaseDriver>, sql: &str) -> Result<Value, DbError> {
    Ok(run_all(driver, sql, 10).await?[0].rows[0][0].clone())
}

/// Recreates the user `name`, whose schema starts empty.
async fn schema(url: &str, name: &str) -> Result<(), DbError> {
    let admin = connect(&ConnectionConfig::Oracle(admin(url))).await?;
    let drop = format!(
        "BEGIN EXECUTE IMMEDIATE 'DROP USER {name} CASCADE'; \
         EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -1918 THEN RAISE; END IF; END;"
    );
    run_all(&admin, &drop, 10).await?;
    let create = format!(
        "CREATE USER {name} IDENTIFIED BY \"{PASSWORD}\" DEFAULT TABLESPACE sysaux QUOTA UNLIMITED ON sysaux; \
         GRANT CREATE SESSION, CREATE TABLE, CREATE VIEW, CREATE PROCEDURE, CREATE TRIGGER, \
           CREATE SEQUENCE TO {name}"
    );
    run_all(&admin, &create, 10).await?;
    admin.close().await;
    Ok(())
}

/// A new schema `name` with a `people` table (ROWS rows covering the common
/// types) and a view, and a driver connected to it.
async fn fixture(url: &str, name: &str) -> Result<Arc<dyn DatabaseDriver>, DbError> {
    schema(url, name).await?;
    let driver = connect(&user(url, name)).await?;
    let setup = format!(
        "CREATE TABLE \"people\" (
             id NUMBER(10) PRIMARY KEY,
             name VARCHAR2(100 CHAR),
             score NUMBER(10, 2),
             ratio BINARY_DOUBLE,
             avatar RAW(16),
             created_at TIMESTAMP(3),
             big NUMBER(19),
             born DATE,
             note CLOB
         );
         CREATE VIEW top_people AS SELECT * FROM \"people\" WHERE score > 100;
         INSERT INTO \"people\"
         SELECT LEVEL, 'person ' || LEVEL, LEVEL * 0.5, LEVEL / 4, CASE LEVEL WHEN 1 THEN HEXTORAW('CAFE') END,
                TIMESTAMP '2026-01-01 00:00:00' + NUMTODSINTERVAL(LEVEL, 'HOUR'),
                CASE LEVEL WHEN 1 THEN 9223372036854775807 ELSE LEVEL END,
                DATE '2000-01-01' + LEVEL, 'note ' || LEVEL
         FROM dual CONNECT BY LEVEL <= {ROWS}"
    );
    let pages = run_all(&driver, &setup, 100).await?;
    assert_eq!(pages[0].rows_affected, Some(ROWS as u64));
    Ok(driver)
}

fn table(schema: &str, name: &str) -> TableRef {
    TableRef {
        schema: Some(schema.into()),
        name: name.into(),
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

#[tokio::test]
async fn introspection_lists_tables_views_and_columns() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_INTRO").await?;
    let found: Vec<_> = driver
        .list_tables()
        .await?
        .into_iter()
        .filter(|t| t.table.schema.as_deref() == Some("CASTOR_INTRO"))
        .map(|t| (t.table.name, t.kind))
        .collect();
    assert_eq!(
        found,
        [
            ("TOP_PEOPLE".into(), TableKind::View),
            ("people".into(), TableKind::Table)
        ]
    );
    run_all(
        &driver,
        "CREATE TABLE kinds (a NUMBER, b INTEGER, c FLOAT, d CHAR(3), e NVARCHAR2(4), f TIMESTAMP WITH TIME ZONE)",
        10,
    )
    .await?;
    let kinds = driver.list_columns(&table("CASTOR_INTRO", "KINDS")).await?;
    let kinds: Vec<_> = kinds.iter().map(|c| c.data_type.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "NUMBER",
            "NUMBER(*,0)",
            "FLOAT(126)",
            "CHAR(3)",
            "NVARCHAR2(4)",
            "TIMESTAMP(6) WITH TIME ZONE"
        ]
    );
    let columns = driver.list_columns(&table("CASTOR_INTRO", "people")).await?;
    assert_eq!(columns.len(), 9);
    assert!(columns[0].primary_key && !columns[0].nullable);
    assert_eq!(columns[1].data_type, "VARCHAR2(100 CHAR)");
    assert_eq!(columns[2].data_type, "NUMBER(10,2)");
    assert!(columns[2].nullable && !columns[2].primary_key);
    Ok(())
}

#[tokio::test]
async fn results_arrive_in_pages_with_decoded_types() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_PAGES").await?;
    let pages = run_all(&driver, "SELECT * FROM \"people\" ORDER BY id;", 500).await?;
    assert_eq!(pages.len(), 3);
    assert_eq!(pages.iter().map(|p| p.rows.len()).sum::<usize>(), ROWS as usize);
    assert_eq!(pages[0].columns[2].type_name, "NUMBER(10,2)");
    assert_eq!(
        pages[0].rows[0],
        [
            Value::Int(1),
            text("person 1"),
            text("0.5"),
            Value::Float(0.25),
            Value::Bytes(vec![0xca, 0xfe]),
            text("2026-01-01 01:00:00"),
            Value::Int(i64::MAX),
            text("2000-01-02 00:00:00"),
            text("note 1"),
        ]
    );
    assert_eq!(pages[0].rows[1][4], Value::Null);
    assert!(pages[2].done);

    let page = &run_all(
        &driver,
        "SELECT 12345678901234567890.123456789 a, 1/3 b, -0.5 c, 1e30 d, CAST(NULL AS NUMBER) e,
                TIMESTAMP '2024-02-29 13:14:15.123456789' f, TIMESTAMP '2024-02-29 13:14:15.5 +02:00' g,
                INTERVAL '-3 04:05:06.7' DAY TO SECOND h, INTERVAL '-2-3' YEAR TO MONTH i,
                DATE '-0044-03-15' j, N'日本 ☕' k, '' l, CAST(0.1 AS BINARY_FLOAT) m FROM dual",
        10,
    )
    .await?[0];
    let row: Vec<_> = page.rows[0].iter().map(Value::to_text).collect();
    assert_eq!(
        row[..12],
        [
            "12345678901234567890.123456789",
            "0.3333333333333333333333333333333333333333",
            "-0.5",
            "1000000000000000000000000000000",
            &Value::Null.to_text(),
            "2024-02-29 13:14:15.123456789",
            "2024-02-29 11:14:15.5 +00:00",
            "-3 04:05:06.7",
            "-2-3",
            "-0044-03-15 00:00:00",
            "日本 ☕",
            &Value::Null.to_text(),
        ]
    );
    let empty = run_all(&driver, "SELECT id, name FROM \"people\" WHERE id < 0", 10).await?;
    assert_eq!(empty[0].columns.len(), 2);
    assert!(empty[0].rows.is_empty());
    let error = run_all(&driver, "SELECT * FROM missing_table", 10)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("ORA-00942") && !message.contains("http"),
        "{message}"
    );
    Ok(())
}

#[tokio::test]
async fn scripts_run_in_one_transaction_with_pl_sql() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_SCRIPT").await?;
    let script = "UPDATE \"people\" SET big = 0 WHERE id <= 10;
        CREATE OR REPLACE FUNCTION twice(n NUMBER) RETURN NUMBER IS
          -- it's only a test; really
          m NUMBER := n * 2;
        BEGIN
          RETURN m;
        END;
        /
        BEGIN
          DELETE FROM \"people\" WHERE id = 1;
          UPDATE \"people\" SET name = q'[it's; fine]' WHERE id = 2;
        END;
        /
        DELETE FROM \"people\" WHERE id = 3;
        SELECT twice(COUNT(*)) AS n FROM \"people\";
        SELECT 'later' FROM dual";
    let pages = run_all(&driver, script, 10).await?;
    assert_eq!(pages[0].rows, [[Value::Int((ROWS - 2) * 2)]]);
    // PL/SQL reports no count.
    assert_eq!(pages[1].rows, [[text("later")]]);
    assert_eq!(pages[1].rows_affected, Some(11));
    let name = one(&driver, "SELECT name FROM \"people\" WHERE id = 2").await?;
    assert_eq!(name, text("it's; fine"));

    // An error undoes the statements before it.
    let failed = run_all(&driver, "DELETE FROM \"people\"; SELECT 1/0 FROM dual", 10).await;
    assert!(failed.is_err());
    let count = one(&driver, "SELECT COUNT(*) FROM \"people\"").await?;
    assert_eq!(count, Value::Int(ROWS - 2));

    // Oracle saves code that does not compile and only warns about it.
    let error = run_all(&driver, "CREATE PROCEDURE broken AS\nBEGIN\n  nowhere;\nEND;", 10)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Line 3") && error.contains("NOWHERE"), "{error}");
    run_all(&driver, "CREATE PROCEDURE fine AS BEGIN NULL; END;", 10).await?;

    // Rows on screen must not keep a lock on the table.
    let mut cursor = driver.execute(
        "UPDATE \"people\" SET big = 1; SELECT * FROM \"people\"".into(),
        QueryOptions::new(10),
    );
    cursor.next_page().await?;
    let update = run_all(&driver, "UPDATE \"people\" SET big = 2", 10);
    let pages = tokio::time::timeout(Duration::from_secs(5), update)
        .await
        .expect("no lock")?;
    assert_eq!(pages[0].rows_affected, Some(ROWS as u64 - 2));
    Ok(())
}

#[tokio::test]
async fn read_only_blocks_writes_but_preserves_browsing() -> Result<(), DbError> {
    let url = require_oracle!();
    let writer = fixture(&url, "CASTOR_SAFE").await?;
    run_all(
        &writer,
        "CREATE FUNCTION sneaky RETURN NUMBER IS PRAGMA AUTONOMOUS_TRANSACTION;
         BEGIN DELETE FROM \"people\"; COMMIT; RETURN 1; END;",
        10,
    )
    .await?;
    let driver = castordb_core::driver::connect_with_access(&user(&url, "CASTOR_SAFE"), true).await?;
    // A read-only transaction may look back a few seconds, to before the table.
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Err(error) = one(&driver, "SELECT COUNT(*) FROM \"people\"").await {
        assert!(error.to_string().contains("ORA-01466"), "{error}");
        assert!(Instant::now() < deadline, "{error}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for sql in [
        "SELECT sneaky() FROM dual",
        "SELECT * FROM \"people\" FOR UPDATE",
        "WITH FUNCTION f RETURN NUMBER IS BEGIN RETURN sneaky(); END; SELECT f() FROM dual",
        "BEGIN DELETE FROM \"people\"; END;",
    ] {
        assert!(run_all(&driver, sql, 10).await.is_err(), "{sql}");
    }
    let plan = driver.explain("SELECT * FROM \"people\" WHERE id = 1").await?;
    assert!(!plan.is_empty());
    let structure = driver.structure(&table("CASTOR_SAFE", "people")).await?;
    assert!(structure.sql.contains("PRIMARY KEY"));
    common::exercise_read_only(driver.as_ref(), Some("CASTOR_SAFE".into())).await
}

#[tokio::test]
async fn transactional_grid_edits() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_EDIT").await?;
    common::exercise_edits(driver.as_ref(), Some("CASTOR_EDIT".into())).await;
    Ok(())
}

/// Every type can be read, written back as shown, and used to find its row.
#[tokio::test]
async fn edits_understand_every_type() -> Result<(), DbError> {
    use castordb_core::edits::{Change, EditPlan, Fields};
    let driver = fixture(&require_oracle!(), "CASTOR_TYPES").await?;
    run_all(
        &driver,
        "CREATE TABLE t (id NUMBER PRIMARY KEY, a DATE, b TIMESTAMP(9), c TIMESTAMP WITH TIME ZONE,
             d TIMESTAMP WITH LOCAL TIME ZONE, e INTERVAL DAY TO SECOND, f INTERVAL YEAR TO MONTH,
             g RAW(4), h BINARY_FLOAT, i BINARY_DOUBLE, j NUMBER, k CHAR(5), l NVARCHAR2(10), m CLOB, n BLOB);
         INSERT INTO t VALUES (1, SYSDATE, SYSTIMESTAMP, TIMESTAMP '2024-02-29 13:14:15.5 +02:00',
             TIMESTAMP '2024-02-29 13:14:15.5 +02:00', INTERVAL '-3 04:05:06.7' DAY TO SECOND,
             INTERVAL '-2-3' YEAR TO MONTH, HEXTORAW('00FF'), 0.1, 1/3, 1/3, 'x', N'☕', 'big', HEXTORAW('01'));
         INSERT INTO t (id) VALUES (2);
         ALTER SESSION SET NLS_DATE_FORMAT = 'DD/MM/YYYY' NLS_TIMESTAMP_FORMAT = 'DD/MM/YYYY'",
        10,
    )
    .await?;
    let place = table("CASTOR_TYPES", "T");
    let columns = driver.list_columns(&place).await?;
    let rows = || async { run_all(&driver, "SELECT * FROM t ORDER BY id", 10).await };
    let before = rows().await?[0].rows.clone();
    assert_eq!(before[0][4], text("2024-02-29 11:14:15.5 +00:00"));

    // The text of the grid goes back in, except the zone of a local time.
    let mut fields: Fields = (1..15).map(|index| (index, before[0][index].clone())).collect();
    fields.insert(4, text("2024-02-29 11:14:15.5"));
    let long = "é'\n".repeat(20_000);
    fields.insert(13, text(&long));
    let changes = [Change::Update(&before[1], &fields)];
    let plan = EditPlan::new(driver.kind(), &place, &columns, changes)?;
    driver.apply_edits(&plan).await?;
    let mut expected = before[0].clone();
    expected[0] = Value::Int(2);
    expected[13] = text(&long);
    assert_eq!(rows().await?[0].rows[1], expected);

    let changes = [Change::Delete(&expected), Change::Delete(&before[0])];
    let plan = EditPlan::new(driver.kind(), &place, &columns, changes)?;
    driver.apply_edits(&plan).await?;
    assert!(rows().await?[0].rows.is_empty());
    Ok(())
}

#[tokio::test]
async fn browse_uses_typed_predicates_and_literal_search() -> Result<(), DbError> {
    use castordb_core::browse::{Browse, Operator, Sort};
    let driver = fixture(&require_oracle!(), "CASTOR_BROWSE").await?;
    let people = table("CASTOR_BROWSE", "people");
    let page = run_all(&driver, "SELECT * FROM \"people\" WHERE id = 1", 500).await?;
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
    let sql = |v: &Browse| v.sql(&people, DriverKind::Oracle, &page[0].columns).unwrap();
    let pages = run_all(&driver, &sql(&view), 500).await?;
    assert_eq!(pages[0].rows.len(), 4);
    assert_eq!(pages[0].rows[0][0], Value::Int(1234));
    view.search = "' OR 1=1 --".into();
    assert!(run_all(&driver, &sql(&view), 500).await?[0].rows.is_empty());
    let preview = people.preview_sql_for(DriverKind::Oracle);
    let pages = run_all(&driver, &preview, 500).await?;
    assert_eq!(pages.iter().map(|p| p.rows.len()).sum::<usize>(), ROWS as usize);
    Ok(())
}

#[tokio::test]
async fn explain_reports_estimates_without_executing_writes() -> Result<(), DbError> {
    use castordb_core::plan::Access;
    let driver = fixture(&require_oracle!(), "CASTOR_EXPLAIN").await?;
    let plan = driver.explain("SELECT * FROM \"people\" WHERE id = 1").await?;
    assert!(plan.iter().any(|step| step.access == Access::Index), "{plan:?}");
    assert!(plan[0].cost.is_some() && plan[0].rows.is_some() && plan[1].depth == 1);
    let plan = driver
        .explain("SELECT * FROM \"people\" WHERE name = 'x'")
        .await?;
    assert!(plan.iter().any(|step| step.access == Access::Scan), "{plan:?}");
    driver.explain("DELETE FROM \"people\"").await?;
    assert!(driver
        .explain("SELECT 1 FROM dual; DELETE FROM \"people\"")
        .await
        .is_err());
    let count = one(&driver, "SELECT COUNT(*) FROM \"people\"").await?;
    assert_eq!(count, Value::Int(ROWS));
    Ok(())
}

#[tokio::test]
async fn foreign_keys_lead_to_their_rows() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_LINKS").await?;
    let schema = Some(String::from("CASTOR_LINKS"));
    common::exercise_references(driver.as_ref(), schema.clone(), schema).await
}

#[tokio::test]
async fn schema_and_compare_follow_foreign_keys() -> Result<(), DbError> {
    use castordb_core::schema::compare::{compare, Kind};
    let driver = fixture(&require_oracle!(), "CASTOR_COMPARE").await?;
    // Other tests change their own schemas meanwhile.
    let own = |mut schema: castordb_core::schema::Schema| {
        let foreign: Vec<_> = (0..schema.tables.len())
            .filter(|&i| schema.tables[i].table.schema.as_deref() != Some("CASTOR_COMPARE"))
            .collect();
        schema.links.retain(|link| !foreign.contains(&link.from.table));
        for index in foreign {
            schema.tables[index].columns.clear();
            schema.tables[index].table = table("OTHER", &index.to_string());
        }
        schema
    };
    let before = own(driver.schema().await?);
    let people = before.tables.iter().find(|t| t.table.name == "people");
    assert!(people.is_some_and(|t| t.columns[0].primary_key && !t.columns[1].primary_key));
    run_all(
        &driver,
        "ALTER TABLE \"people\" ADD manager_id NUMBER(10) REFERENCES \"people\"(id); \
         ALTER TABLE \"people\" MODIFY name NOT NULL",
        10,
    )
    .await?;
    let after = own(driver.schema().await?);
    let changes: Vec<_> = compare((&before, driver.kind()), (&after, driver.kind()))
        .into_iter()
        .filter(|change| format!("{change:?}").contains("people"))
        .collect();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0].kind(), Kind::Added);
    assert!(changes[0]
        .after
        .as_deref()
        .is_some_and(|s| s.contains("people") && s.contains("ID")));
    assert_eq!(changes[1].kind(), Kind::Changed);
    Ok(())
}

#[tokio::test]
async fn login_problems_are_explained() -> Result<(), DbError> {
    let url = require_oracle!();
    let failure = |config: OracleConfig| async move {
        connect(&ConnectionConfig::Oracle(config))
            .await
            .err()
            .expect("must fail")
            .to_string()
    };
    let mut bad = admin(&url);
    bad.password = Some("definitely-wrong".into());
    let message = failure(bad).await;
    assert!(message.contains("ORA-01017"), "{message}");
    assert!(!message.contains("definitely-wrong"));
    let mut bad = admin(&url);
    bad.database = "NOWHERE".into();
    let message = failure(bad).await;
    assert!(message.contains("no service named \"NOWHERE\""), "{message}");
    let mut bad = admin(&url);
    bad.ssl_mode = castordb_core::SslMode::Require;
    let message = failure(bad).await;
    assert!(message.contains("TLS failed"), "{message}");

    // Another kind of server on that port.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut socket, _)) = listener.accept().await {
            let _ = socket.read(&mut [0; 1024]).await;
            let _ = socket.write_all(b"\0\x04SSH-2.0-test\r\n").await;
        }
    });
    let mut bad = admin(&url);
    (bad.host, bad.port) = ("127.0.0.1".into(), port);
    bad.ssl_mode = castordb_core::SslMode::Disable;
    let message = failure(bad).await;
    assert!(message.contains("does not speak Oracle's protocol"), "{message}");
    Ok(())
}

#[tokio::test]
async fn cancel_stops_the_query_on_the_server() -> Result<(), DbError> {
    let url = require_oracle!();
    let driver = fixture(&url, "CASTOR_CANCEL").await?;
    let admin = connect(&ConnectionConfig::Oracle(admin(&url))).await?;
    for sql in [
        "SELECT COUNT(*) FROM all_objects a, all_objects b, all_objects c",
        "BEGIN LOOP NULL; END LOOP; END;",
    ] {
        let options = QueryOptions::new(100);
        let cancel = options.cancel.clone();
        let mut cursor = driver.execute(sql.into(), options);
        let active = "SELECT COUNT(*) FROM v$session WHERE username = 'CASTOR_CANCEL' AND status = 'ACTIVE'";
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(one(&admin, active).await?, Value::Int(1), "{sql}");
        let started = Instant::now();
        cancel.cancel();
        let result = cursor.next_page().await;
        assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
        while one(&admin, active).await? != Value::Int(0) {
            assert!(started.elapsed() < Duration::from_secs(4), "still running: {sql}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    // Closing a tab halfway through a result frees its connection.
    for _ in 0..20 {
        let sql = "SELECT * FROM \"people\"".into();
        driver.execute(sql, QueryOptions::new(10)).next_page().await?;
    }
    Ok(())
}

/// CSV import converts to the column's type; a row the server rejects rolls
/// back every row, and a new table goes away again.
#[tokio::test]
async fn csv_import_inserts_rows_and_rolls_back_on_error() -> Result<(), DbError> {
    use castordb_core::import::{self, ColumnType, ImportColumn, ImportPlan};
    use tokio_util::sync::CancellationToken;

    let driver = fixture(&require_oracle!(), "CASTOR_CSV").await?;
    let run =
        |plan: ImportPlan| import::import_file(Arc::clone(&driver), plan, CancellationToken::new(), |_| {});
    let dir = tempfile::tempdir().expect("temp dir");
    let csv = dir.path().join("people.csv");
    let mut body = String::from("id;name;score;active;born;seen;note\n");
    for n in 1..=ROWS {
        body.push_str(&format!(
            "{n};\"person \"\"{n}\"\"\";{n}.5;{};2000-01-{:02};2026-01-02T03:04:05.678Z;\n",
            n % 2 == 0,
            n % 28 + 1
        ));
    }
    std::fs::write(&csv, &body).expect("write csv");
    let preview = import::preview(&csv, None).expect("preview");
    let plan = ImportPlan {
        path: csv.clone(),
        options: preview.options,
        table: table("CASTOR_CSV", "Imported"),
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
    let pages = run_all(
        &driver,
        "SELECT COUNT(*), SUM(\"active\"), MIN(\"name\"), COUNT(\"note\"), MAX(\"born\"), MAX(\"seen\"), \
         MAX(\"score\") FROM \"Imported\"",
        10,
    )
    .await?;
    assert_eq!(
        pages[0].rows[0],
        [
            Value::Int(ROWS),
            Value::Int(ROWS / 2),
            text("person \"1\""),
            Value::Int(0),
            text("2000-01-28 00:00:00"),
            text("2026-01-02 03:04:05.678"),
            text("1234.5"),
        ]
    );

    // An existing table whose last row breaks a CHECK.
    let long = "ñ".repeat(30_000);
    run_all(
        &driver,
        "CREATE TABLE scores (who CLOB NOT NULL, points INT, seen DATE, at TIMESTAMP WITH TIME ZONE,
             CONSTRAINT points_check CHECK (points < 5000))",
        10,
    )
    .await?;
    let into_scores = ImportPlan {
        table: table("CASTOR_CSV", "SCORES"),
        create: false,
        columns: [
            (1, "WHO", ColumnType::Text),
            (0, "POINTS", ColumnType::Integer),
            (5, "SEEN", ColumnType::Text),
            (5, "AT", ColumnType::DateTime),
        ]
        .map(|(source, name, kind)| ImportColumn {
            source,
            name: name.into(),
            kind,
        })
        .into(),
        ..plan.clone()
    };
    let last = "late;1.5;true;2000-01-01;2026-01-02T03:04:05+02:00;\n";
    std::fs::write(&csv, format!("{body}5000;{last}")).expect("write csv");
    let error = run(into_scores.clone()).await.expect_err("check violation");
    assert!(error.to_string().contains("POINTS_CHECK"), "{error}");
    assert_eq!(one(&driver, "SELECT COUNT(*) FROM scores").await?, Value::Int(0));
    std::fs::write(&csv, format!("{body}4999;{long}{last}")).expect("write csv");
    assert_eq!(run(into_scores).await?, ROWS as u64 + 1);
    let sql = "SELECT LENGTH(who), seen, at FROM scores WHERE points = 4999";
    assert_eq!(
        run_all(&driver, sql, 10).await?[0].rows[0],
        [
            Value::Int(30_004),
            text("2026-01-02 03:04:05"),
            text("2026-01-02 01:04:05 +00:00")
        ]
    );

    let failed = ImportPlan {
        table: table("CASTOR_CSV", "half"),
        columns: vec![ImportColumn {
            source: 1,
            name: "points".into(),
            kind: ColumnType::Integer,
        }],
        ..plan
    };
    assert!(run(failed).await.is_err());
    let tables = driver.list_tables().await?;
    assert!(!tables.iter().any(|t| t.table.name == "half"));
    Ok(())
}

#[tokio::test]
async fn excel_and_parquet_export_keep_types_unicode_and_nulls() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_EXPORT").await?;
    common::export_keeps_types(
        driver.as_ref(),
        "SELECT 1 AS \"id\", N'Café ☕ 東京' AS \"name\", CAST(2.5 AS BINARY_DOUBLE) AS \"score\", \
                NULL AS \"missing\", '=1+1' AS \"formula\" FROM dual \
         UNION ALL SELECT 2, N'second', -1.25, NULL, '@sum' FROM dual ORDER BY 1",
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn query_parameters_keep_their_values() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_PARAMS").await?;
    common::parameters_keep_values(driver.as_ref()).await;
    Ok(())
}

#[tokio::test]
async fn formatted_sql_keeps_its_results() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_FORMAT").await?;
    common::formatting_keeps_results(
        driver.as_ref(),
        &[
            "select q'[it's; -- not a comment]' x, 'a''b' y, 1/2 z from dual where 1=1 and rownum<2",
            "declare n number:=0; begin for r in 1..3 loop n:=n+r**2; end loop; \
             update \"people\" set big=n where id=1; end;\n/\nselect big from \"people\" where id=1",
        ],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_STRUCTURE").await?;
    let structure = common::exercise_structure(
        driver.as_ref(),
        Some("CASTOR_STRUCTURE".into()),
        "seq NUMBER GENERATED ALWAYS AS IDENTITY (START WITH 5 INCREMENT BY 2), \
         twice NUMBER GENERATED ALWAYS AS (price * 2) VIRTUAL, \"Quoted\" RAW(4), \
         zoned TIMESTAMP WITH TIME ZONE DEFAULT SYSTIMESTAMP, ",
        Some((
            "CREATE TRIGGER st_log AFTER INSERT OR UPDATE ON {s} FOR EACH ROW \
             BEGIN IF :new.price < 0 THEN NULL; END IF; END;",
            "AFTER EACH ROW INSERT OR UPDATE",
        )),
    )
    .await?;
    for part in ["START WITH 5 INCREMENT BY 2", "\"PRICE\"*2", "\"Quoted\" RAW(4)"] {
        assert!(structure.sql.contains(part), "{part}: {}", structure.sql);
    }
    run_all(
        &driver,
        "CREATE INDEX st_down ON \"st Shops\" (price DESC, UPPER(name))",
        10,
    )
    .await?;
    let structure = driver.structure(&table("CASTOR_STRUCTURE", "st Shops")).await?;
    let index = structure.indexes.iter().find(|index| index.name == "ST_DOWN");
    assert_eq!(
        index.map(|i| i.detail.as_str()),
        Some("(PRICE DESC, UPPER(\"NAME\"))")
    );
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_INSERT").await?;
    let columns =
        "(id NUMBER PRIMARY KEY, \"na me\" CLOB, score BINARY_DOUBLE, price NUMBER(12, 4), bin RAW(4), \
                   day DATE, at TIMESTAMP WITH TIME ZONE, span INTERVAL DAY TO SECOND)";
    common::inserts_rebuild_a_table(
        driver.as_ref(),
        &format!(
            "CREATE TABLE \"source\" {columns}; CREATE TABLE \"copy\" {columns};
             INSERT INTO \"source\" VALUES (1, 'O''Neil \\ ☕; ' || CHR(10) || '/' || CHR(10), 0.1, 12345.6789,
                HEXTORAW('00FF'), DATE '2026-01-02', TIMESTAMP '2026-01-02 03:04:05.678 +02:00',
                INTERVAL '1 02:03:04.5' DAY TO SECOND);
             INSERT INTO \"source\" (id, score) VALUES (2, -BINARY_DOUBLE_INFINITY);
             INSERT INTO \"source\" (id, score, \"na me\") VALUES (3, BINARY_DOUBLE_INFINITY,
                TO_CLOB(RPAD('é', 3000, 'é')) || RPAD('b', 3000, 'b;'))"
        ),
        table("CASTOR_INSERT", "copy"),
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_running_query_is_listed_and_stopped() -> Result<(), DbError> {
    let config = admin(&require_oracle!());
    let driver = connect(&ConnectionConfig::Oracle(config)).await?;
    common::a_running_query_is_listed_and_stopped(
        driver.as_ref(),
        "SELECT /* castor_slow */ COUNT(*) FROM (SELECT LEVEL FROM dual CONNECT BY LEVEL <= 10000),
           (SELECT LEVEL FROM dual CONNECT BY LEVEL <= 10000),
           (SELECT LEVEL FROM dual CONNECT BY LEVEL <= 10000)",
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn rows_match_another_engine() -> Result<(), DbError> {
    let url = require_oracle!();
    schema(&url, "CASTOR_DIFF").await?;
    let types = [
        "NUMBER(1)",
        "NUMBER(9, 2)",
        "TIMESTAMP",
        "DATE",
        "CHAR(36)",
        "BINARY_DOUBLE",
    ];
    common::rows_match_another_engine(user(&url, "CASTOR_DIFF"), Some("CASTOR_DIFF"), types, "").await;
    Ok(())
}

#[tokio::test]
async fn transactions() -> Result<(), DbError> {
    let url = require_oracle!();
    schema(&url, "CASTOR_TX").await?;
    transaction::exercise(user(&url, "CASTOR_TX")).await;
    Ok(())
}

#[tokio::test]
async fn a_backup_can_be_run_again() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_BACKUP").await?;
    common::a_backup_can_be_run_again(
        driver.as_ref(),
        &["CASTOR_BACKUP"],
        [
            "CREATE TABLE parent (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, next NUMBER REFERENCES parent, bin RAW(4));
             CREATE TABLE \"a child\" (id NUMBER PRIMARY KEY, parent NUMBER REFERENCES parent,
               twice NUMBER GENERATED ALWAYS AS (id * 2) VIRTUAL, note VARCHAR2(40) DEFAULT 'x');
             ALTER TABLE parent ADD child NUMBER REFERENCES \"a child\";
             CREATE INDEX notes ON \"a child\" (UPPER(note));
             INSERT INTO parent (bin) SELECT HEXTORAW('00FF') FROM dual CONNECT BY LEVEL <= 1100;
             INSERT INTO \"a child\" (id, parent, note) VALUES (7, 2, 'it''s &one; ' || CHR(10) || '/' || CHR(10));
             UPDATE parent SET next = id + 1, child = 7 WHERE id < 1100;
             CREATE TRIGGER wipe BEFORE INSERT ON parent FOR EACH ROW BEGIN :new.bin := NULL; END;
/
             CREATE VIEW \"z view\" AS SELECT note FROM \"a child\";
             CREATE VIEW \"a view\" AS SELECT note FROM \"z view\"",
            "DROP VIEW top_people; DROP TABLE \"people\"; DROP VIEW \"a view\"; DROP VIEW \"z view\"; DROP TABLE parent CASCADE CONSTRAINTS PURGE;
             DROP TABLE \"a child\" CASCADE CONSTRAINTS PURGE",
            "INSERT INTO parent (child) VALUES (7)",
        ],
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_DESIGN").await?;
    let types = ["VARCHAR2(20)", "NUMBER", "VARCHAR2(50)"];
    common::a_design_creates_and_changes_a_table(driver.as_ref(), Some("CASTOR_DESIGN".into()), types).await;
    Ok(())
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() -> Result<(), DbError> {
    let url = require_oracle!();
    for name in ["CASTOR_HERE", "CASTOR_THERE"] {
        schema(&url, name).await?;
    }
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id NUMBER PRIMARY KEY, code CHAR(3), price NUMBER(30, 10), part FLOAT, day DATE,
                 at TIMESTAMP(3) WITH TIME ZONE, here TIMESTAMP WITH LOCAL TIME ZONE, bin RAW(4), doc CLOB, pic BLOB,
                 span INTERVAL DAY TO SECOND, ratio BINARY_DOUBLE, whole INTEGER);;
               INSERT INTO castor_copy_own VALUES (1, 'ñ', 12345678901234567890.0123456789, 1.25,
                 TO_DATE('2026-01-02 03:04:05', 'YYYY-MM-DD HH24:MI:SS'), TIMESTAMP '2026-01-02 03:04:05.678 +05:30',
                 TIMESTAMP '2026-01-02 03:04:05', HEXTORAW('00FF'), 'x', HEXTORAW('CAFE'), INTERVAL '1 02:03:04' DAY TO SECOND,
                 0.1, 7);;
               INSERT INTO castor_copy_own (id) VALUES (2)";
    transfer::exercise(
        user(&url, "CASTOR_HERE"),
        Some("CASTOR_HERE"),
        [drop, own],
        Some((user(&url, "CASTOR_THERE"), Some("CASTOR_THERE"), drop)),
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() -> Result<(), DbError> {
    let url = require_oracle!();
    for name in ["CASTOR_SYNC", "CASTOR_SYNC2"] {
        schema(&url, name).await?;
    }
    transfer::match_structures(user(&url, "CASTOR_SYNC"), user(&url, "CASTOR_SYNC2")).await;
    Ok(())
}

#[tokio::test]
async fn invented_rows_fit_their_tables() -> Result<(), DbError> {
    let url = require_oracle!();
    schema(&url, "CASTOR_FAKE").await?;
    transfer::invent(user(&url, "CASTOR_FAKE")).await;
    Ok(())
}

#[tokio::test]
async fn routines_are_listed_and_created_again() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_ROUTINES").await?;
    routines::routines_are_listed_and_created_again(
        driver.as_ref(),
        &[
            (
                "function CASTOR_ROUTINES.add one",
                "CREATE FUNCTION \"add one\"(a NUMBER) RETURN NUMBER IS\nb NUMBER;\nBEGIN\nb := a + 1;\nRETURN b;\nEND;",
                "DROP FUNCTION \"add one\"",
            ),
            (
                "procedure CASTOR_ROUTINES.TIDY",
                "CREATE PROCEDURE tidy IS BEGIN NULL; END;",
                "DROP PROCEDURE tidy",
            ),
            (
                "package CASTOR_ROUTINES.TOOLS",
                "CREATE PACKAGE tools AS\nFUNCTION one RETURN NUMBER;\nEND;",
                "DROP PACKAGE tools",
            ),
        ],
    )
    .await
}

#[tokio::test]
async fn a_script_returns_every_result() -> Result<(), DbError> {
    let driver = fixture(&require_oracle!(), "CASTOR_RESULTS").await?;
    let change = "UPDATE \"people\" SET big = 1";
    common::a_script_returns_every_result(driver.as_ref(), "\"people\"", change).await;
    Ok(())
}

#[tokio::test]
async fn users_and_permissions_are_shown() -> Result<(), DbError> {
    let url = require_oracle!();
    let owner = fixture(&url, "CASTOR_PERM").await?;
    schema(&url, "CASTOR_PERM_ANA").await?;
    let admin = connect(&ConnectionConfig::Oracle(admin(&url))).await?;
    let clean =
        "BEGIN FOR r IN (SELECT role FROM dba_roles WHERE role IN ('CASTOR_READERS', 'CASTOR_BASE')) LOOP
                   EXECUTE IMMEDIATE 'DROP ROLE ' || r.role; END LOOP; END;";
    permissions::run(admin.as_ref(), clean).await;
    let grants = "CREATE TABLE perm_other (id NUMBER);
         GRANT UPDATE (name, note) ON \"people\" TO CASTOR_PERM_ANA";
    permissions::run(owner.as_ref(), grants).await;
    let roles = "CREATE ROLE castor_readers; CREATE ROLE castor_base; GRANT castor_base TO castor_readers;
         GRANT castor_readers TO CASTOR_PERM_ANA; GRANT SELECT ON CASTOR_PERM.\"people\" TO castor_base;
         GRANT READ ON CASTOR_PERM.perm_other TO castor_readers;
         GRANT DELETE ANY TABLE TO castor_base";
    permissions::run(admin.as_ref(), roles).await;

    let accounts = permissions::accounts(admin.as_ref(), true).await;
    let ana = permissions::find(&accounts, "CASTOR_PERM_ANA");
    assert_eq!(
        (ana.role, ana.member_of.as_slice()),
        (false, ["CASTOR_READERS".to_owned()].as_slice())
    );
    assert!(permissions::find(&accounts, "CASTOR_BASE").role);
    let limited = connect(&user(&url, "CASTOR_PERM_ANA")).await?;
    let accounts = permissions::accounts(limited.as_ref(), false).await;
    assert!(permissions::find(&accounts, "CASTOR_PERM_ANA").current);
    let ana = [
        "people: SELECT, UPDATE (some columns), DELETE",
        "PERM_OTHER: SELECT, DELETE",
    ];
    for driver in [&admin, &limited] {
        permissions::can(driver.as_ref(), "CASTOR_PERM_ANA", &ana).await;
    }
    let everything = "SELECT, INSERT, UPDATE, DELETE, REFERENCES, INDEX, ALTER, DROP";
    permissions::can(owner.as_ref(), "CASTOR_PERM", &[&format!("people: {everything}")]).await;
    limited.close().await;
    permissions::run(admin.as_ref(), clean).await;
    Ok(())
}
