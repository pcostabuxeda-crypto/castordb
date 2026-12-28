//! End-to-end tests of the MySQL / MariaDB driver.
//!
//! They need a server and are skipped unless `CASTORDB_MYSQL_URL` is set, e.g.:
//!
//! ```sh
//! docker run -d --name castordb-mysql -e MYSQL_ROOT_PASSWORD=castordb -e MYSQL_DATABASE=castordb_test \
//!     -p 127.0.0.1:53306:3306 mysql:8
//! CASTORDB_MYSQL_URL=mysql://root:castordb@127.0.0.1:53306/castordb_test cargo test -p castordb-core
//! ```
//!
//! The account must be able to create databases: each test works in its own
//! database, so tests can run in parallel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::{
    connect, ConnectionConfig, DatabaseDriver, DbError, DriverKind, MySqlConfig, Page, QueryOptions,
    TableKind, TableRef, Value,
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

fn mysql_url() -> Option<String> {
    std::env::var("CASTORDB_MYSQL_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

/// Returns the server URL, or skips the test when none is configured.
macro_rules! require_mysql {
    () => {
        match mysql_url() {
            Some(url) => url,
            None => {
                eprintln!("skipped: set CASTORDB_MYSQL_URL to run MySQL tests");
                return;
            }
        }
    };
}

fn config(url: &str, database: &str) -> MySqlConfig {
    let mut config = MySqlConfig::from_url(url).expect("CASTORDB_MYSQL_URL must be a valid mysql:// URL");
    config.database = database.into();
    config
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

/// Recreates `database` with a `people` table (ROWS rows covering the common
/// types) and a view, and returns a driver connected to it.
async fn fixture(url: &str, database: &str) -> Arc<dyn DatabaseDriver> {
    let admin = connect(&ConnectionConfig::MySql(MySqlConfig::from_url(url).expect("url")))
        .await
        .expect("connect");
    run_all(
        &admin,
        &format!("DROP DATABASE IF EXISTS {database}; CREATE DATABASE {database} CHARACTER SET utf8mb4"),
        10,
    )
    .await
    .expect("create database");
    admin.close().await;
    let driver = connect(&ConnectionConfig::MySql(config(url, database)))
        .await
        .expect("connect");
    // Works on MySQL and MariaDB alike, without recursion limits.
    let digits = format!(
        "({})",
        (0..10)
            .map(|d| format!("SELECT {d} AS d"))
            .collect::<Vec<_>>()
            .join(" UNION ALL ")
    );
    let setup = format!(
        "CREATE TABLE people (
             id INT AUTO_INCREMENT PRIMARY KEY,
             name VARCHAR(100) NOT NULL,
             score DECIMAL(10, 2),
             active BOOLEAN,
             ratio DOUBLE,
             small SMALLINT,
             avatar VARBINARY(16),
             created_at DATETIME,
             big BIGINT UNSIGNED
         );
         CREATE VIEW top_people AS SELECT * FROM people WHERE score > 100;
         INSERT INTO people (name, score, active, ratio, small, avatar, created_at, big)
         SELECT CONCAT('person ', n), n * 0.5, n % 2 = 0, n / 4.0, n % 100,
                CASE WHEN n = 1 THEN X'CAFE' END,
                TIMESTAMP '2026-01-01 00:00:00' + INTERVAL n HOUR,
                CASE WHEN n = 1 THEN 18446744073709551615 ELSE n END
         FROM (SELECT a.d + 10 * b.d + 100 * c.d + 1000 * e.d + 1 AS n
               FROM {digits} a, {digits} b, {digits} c, {digits} e) g
         WHERE n <= {ROWS} ORDER BY n;"
    );
    let pages = run_all(&driver, &setup, 100).await.expect("setup");
    assert_eq!(pages.last().expect("last page").rows_affected, Some(ROWS as u64));
    driver
}

fn people() -> TableRef {
    TableRef {
        schema: None,
        name: "people".into(),
    }
}

#[tokio::test]
async fn introspection_lists_tables_views_and_columns() {
    let driver = fixture(&require_mysql!(), "castor_intro").await;
    let tables = driver.list_tables().await.expect("tables");
    let found: Vec<_> = tables.iter().map(|t| (t.table.name.as_str(), t.kind)).collect();
    assert_eq!(
        found,
        [("people", TableKind::Table), ("top_people", TableKind::View)]
    );
    assert!(tables.iter().all(|t| t.table.schema.is_none()));
    let columns = driver.list_columns(&people()).await.expect("columns");
    assert_eq!(columns.len(), 9);
    assert!(columns[0].primary_key && !columns[0].nullable);
    assert_eq!(columns[1].data_type, "varchar(100)");
    assert!(columns[2].nullable && !columns[2].primary_key);
}

#[tokio::test]
async fn results_arrive_in_pages_with_decoded_types() {
    let driver = fixture(&require_mysql!(), "castor_pages").await;
    let pages = run_all(&driver, "SELECT * FROM people ORDER BY id", 500)
        .await
        .expect("run");
    assert_eq!(pages.len(), 3);
    assert_eq!(pages.iter().map(|p| p.rows.len()).sum::<usize>(), ROWS as usize);
    let first = &pages[0].rows[0];
    assert_eq!(first[0], Value::Int(1));
    assert_eq!(first[1], Value::Text("person 1".into()));
    assert_eq!(first[2], Value::Text("0.50".into()));
    assert_eq!(first[3], Value::Bool(false));
    assert_eq!(first[4], Value::Float(0.25));
    assert_eq!(first[5], Value::Int(1));
    assert_eq!(first[6], Value::Bytes(vec![0xca, 0xfe]));
    assert_eq!(first[7], Value::Text("2026-01-01 01:00:00".into()));
    assert_eq!(first[8], Value::Text("18446744073709551615".into()));
    assert_eq!(pages[0].rows[1][6], Value::Null);
    assert!(pages.last().expect("last").done);

    let pages = run_all(
        &driver,
        "UPDATE people SET small = 0 WHERE id <= 10; DELETE FROM people WHERE id = 1",
        10,
    )
    .await
    .expect("dml");
    assert_eq!(pages.last().expect("last").rows_affected, Some(11));
    let empty = run_all(&driver, "SELECT id, name FROM people WHERE id < 0", 10)
        .await
        .expect("empty");
    assert_eq!(empty[0].columns.len(), 2);
    assert!(run_all(&driver, "SELECT * FROM missing_table", 10).await.is_err());
}

#[tokio::test]
async fn read_only_blocks_writes_but_preserves_browsing() -> Result<(), DbError> {
    let Some(url) = mysql_url() else { return Ok(()) };
    let _writer = fixture(&url, "castor_safe").await;
    let config = ConnectionConfig::MySql(config(&url, "castor_safe"));
    let driver = castordb_core::driver::connect_with_access(&config, true).await?;
    // MariaDB before 11.1 only knows the older name.
    let pages = match run_all(&driver, "SELECT @@transaction_read_only", 10).await {
        Ok(pages) => pages,
        Err(_) => run_all(&driver, "SELECT @@tx_read_only", 10).await?,
    };
    assert_eq!(pages[0].rows[0][0], Value::Int(1));
    // `TABLE people` is MySQL-only, so only SHOW is checked on both servers.
    assert!(run_all(&driver, "SHOW TABLES", 10).await.is_ok());
    assert!(run_all(&driver, "SET SESSION TRANSACTION READ WRITE", 10)
        .await
        .is_err());
    common::exercise_read_only(driver.as_ref(), None).await
}

#[tokio::test]
async fn transactional_grid_edits() {
    let driver = fixture(&require_mysql!(), "castor_edit").await;
    common::exercise_edits(driver.as_ref(), None).await;
}

#[tokio::test]
async fn browse_uses_typed_predicates_and_literal_search() {
    use castordb_core::browse::{Browse, Operator, Sort};
    let driver = fixture(&require_mysql!(), "castor_browse").await;
    let page = run_all(&driver, "SELECT * FROM people LIMIT 1", 500)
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
    let sql = |v: &Browse| v.sql(&people(), DriverKind::MySql, &page[0].columns).unwrap();
    let pages = run_all(&driver, &sql(&view), 500).await.unwrap();
    assert_eq!(pages[0].rows.len(), 4);
    assert_eq!(pages[0].rows[0][0], Value::Int(1234));
    view.search = r"\' OR TRUE -- ".into();
    assert!(run_all(&driver, &sql(&view), 500).await.unwrap()[0]
        .rows
        .is_empty());
    let preview = people().preview_sql_for(DriverKind::MySql);
    assert_eq!(
        run_all(&driver, &preview, 2000).await.unwrap()[0].rows.len(),
        ROWS as usize
    );
}

#[tokio::test]
async fn explain_reports_estimates_without_executing_writes() -> Result<(), DbError> {
    use castordb_core::plan::Access;
    let Some(url) = mysql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_explain").await;
    let plan = driver.explain("SELECT * FROM people WHERE id = 1").await?;
    assert!(plan.iter().any(|step| step.access == Access::Index), "{plan:?}");
    let plan = driver.explain("SELECT * FROM people WHERE name = 'x'").await?;
    assert!(
        plan.iter()
            .any(|step| step.access == Access::Scan && step.rows.is_some()),
        "{plan:?}"
    );
    driver.explain("DELETE FROM people").await?;
    assert!(driver.explain("SELECT 1; DELETE FROM people").await.is_err());
    let pages = run_all(&driver, "SELECT COUNT(*) FROM people", 10).await?;
    assert_eq!(pages[0].rows[0][0], Value::Int(ROWS));
    Ok(())
}

#[tokio::test]
async fn foreign_keys_lead_to_their_rows() -> Result<(), DbError> {
    let Some(url) = mysql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_references").await;
    common::exercise_references(driver.as_ref(), None, None).await
}

#[tokio::test]
async fn schema_and_compare_follow_foreign_keys() -> Result<(), DbError> {
    use castordb_core::schema::compare::{compare, Kind};
    let Some(url) = mysql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_compare").await;
    let before = driver.schema().await?;
    run_all(
        &driver,
        "ALTER TABLE people ADD COLUMN manager_id INT, ADD FOREIGN KEY (manager_id) REFERENCES people(id), \
         MODIFY name VARCHAR(100) NULL",
        10,
    )
    .await?;
    let after = driver.schema().await?;
    let changes = compare((&before, driver.kind()), (&after, driver.kind()));
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0].kind(), Kind::Added);
    assert_eq!(changes[1].kind(), Kind::Changed);
    Ok(())
}

#[tokio::test]
async fn wrong_password_is_reported() {
    let url = require_mysql!();
    let mut bad = config(&url, "castordb_test");
    bad.password = Some("definitely-wrong".into());
    let error = connect(&ConnectionConfig::MySql(bad))
        .await
        .err()
        .expect("must fail");
    let message = error.to_string();
    assert!(message.contains("Access denied"), "{message}");
    assert!(!message.contains("definitely-wrong"));
}

#[tokio::test]
async fn cancel_stops_the_query_on_the_server() {
    let driver = fixture(&require_mysql!(), "castor_cancel").await;
    let marker = "castordb_cancel_test";
    let options = QueryOptions::new(100);
    let cancel = options.cancel.clone();
    let mut cursor = driver.execute(format!("SELECT SLEEP(30), '{marker}'"), options);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = Instant::now();
    cancel.cancel();
    let result = cursor.next_page().await;
    assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    // KILL QUERY must stop the server-side statement well before 30 s.
    let probe = format!(
        "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
         WHERE INFO LIKE '%SLEEP(30), ''{marker}''%' AND ID <> CONNECTION_ID()"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pages = run_all(&driver, &probe, 10).await.expect("probe");
        if pages[0].rows[0][0] == Value::Int(0) {
            break;
        }
        assert!(Instant::now() < deadline, "server query still running");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// CSV import inserts every row in one transaction: a new table gets the
/// detected types, and a row the server rejects rolls back every row.
#[tokio::test]
async fn csv_import_inserts_rows_and_rolls_back_on_error() {
    use castordb_core::import::{self, ImportColumn, ImportPlan};
    use tokio_util::sync::CancellationToken;

    let driver = fixture(&require_mysql!(), "castor_csv").await;
    run_all(
        &driver,
        "CREATE TABLE scores (who TEXT NOT NULL, points INT, CONSTRAINT points_check CHECK (points < 5000))",
        10,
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
    let plan = ImportPlan {
        path: csv.clone(),
        options: preview.options,
        table: TableRef {
            schema: None,
            name: "Imported".into(),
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
        "SELECT COUNT(*), SUM(active), MIN(name), COUNT(note) FROM `Imported`",
        10,
    )
    .await
    .expect("check");
    assert_eq!(pages[0].rows[0][0], Value::Int(ROWS));
    assert_eq!(pages[0].rows[0][2], Value::Text("person \"1\"".into()));

    // Existing table, two mapped columns; the last row breaks the CHECK.
    std::fs::write(&csv, format!("{text}5000;late;1.5;true;2000-01-01;\n")).expect("write csv");
    let into_scores = ImportPlan {
        table: TableRef {
            schema: None,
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
    assert!(error.to_string().contains("points_check"), "{error}");
    let left = run_all(&driver, "SELECT COUNT(*) FROM scores", 10)
        .await
        .expect("count");
    assert_eq!(left[0].rows[0], [Value::Int(0)]);
}

#[tokio::test]
async fn excel_and_parquet_export_keep_types_unicode_and_nulls() {
    let driver = fixture(&require_mysql!(), "castor_export").await;
    common::export_keeps_types(driver.as_ref(), "SELECT 1 AS id, 'Café ☕ 東京' AS name, 2.5e0 AS score, NULL AS missing, '=1+1' AS formula UNION ALL SELECT 2, 'second', -1.25e0, NULL, '@sum' ORDER BY id").await;
}

#[tokio::test]
async fn query_parameters_keep_their_values() {
    let driver = fixture(&require_mysql!(), "castor_params").await;
    common::parameters_keep_values(driver.as_ref()).await;
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let Some(url) = mysql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_structure").await;
    let structure = common::exercise_structure(
        driver.as_ref(),
        None,
        "body TEXT, KEY st_prefix (body(10)), FULLTEXT KEY st_words (body),",
        Some((
            "CREATE TRIGGER st_log BEFORE INSERT ON {s} FOR EACH ROW SET NEW.name = TRIM(NEW.name)",
            "BEFORE INSERT",
        )),
    )
    .await?;
    assert!(!structure.rebuilt);
    let detail = |name: &str| {
        let found = structure.indexes.iter().find(|index| index.name == name);
        found.map(|index| index.detail.as_str())
    };
    assert_eq!(detail("st_prefix"), Some("(body(10))"));
    assert_eq!(detail("st_words"), Some("FULLTEXT (body)"));
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() {
    let driver = fixture(&require_mysql!(), "castor_insert").await;
    let columns = "(id BIGINT UNSIGNED PRIMARY KEY, `na``me` TEXT, score DOUBLE, price DECIMAL(20,4), raw VARBINARY(9), \
                   day DATE, at DATETIME(6), hour TIME, flag BOOL, bits BIT(9), doc JSON, kind ENUM('a','b'), place POINT)";
    common::inserts_rebuild_a_table(
        driver.as_ref(),
        &format!(
            "CREATE TABLE source {columns}; CREATE TABLE copy {columns};
             INSERT INTO source VALUES
               (1, 'O''Neil \\\\ ☕\n', 0.1, 12345.6789, X'00FF', '2026-01-02', '2026-01-02 03:04:05.678901', '-01:02:03',
                true, b'101', '{{\"a\": \"x\\\\\\\\y\"}}', 'b', ST_GeomFromText('POINT(1 2)')),
               (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (18446744073709551615, '', 1e300, -1, X'', '1000-01-01', '1000-01-01', '00:00:00', false, b'0', '[]', 'a', NULL);"
        ),
        castordb_core::TableRef { schema: None, name: "copy".into() },
    )
    .await;
}

#[tokio::test]
async fn a_running_query_is_listed_and_stopped() {
    let driver = fixture(&require_mysql!(), "castor_activity").await;
    common::a_running_query_is_listed_and_stopped(
        driver.as_ref(),
        "SELECT /* castor_slow */ COUNT(*) FROM information_schema.COLUMNS a, information_schema.COLUMNS b, information_schema.COLUMNS c",
    )
    .await;
}

#[tokio::test]
async fn rows_match_another_engine() {
    let config = MySqlConfig::from_url(&require_mysql!()).expect("url");
    let types = [
        "BOOLEAN",
        "DECIMAL(9, 2)",
        "DATETIME(6)",
        "DATE",
        "CHAR(36)",
        "DOUBLE",
    ];
    common::rows_match_another_engine(ConnectionConfig::MySql(config), None, types, "").await;
}

#[tokio::test]
async fn transactions() {
    let url = require_mysql!();
    fixture(&url, "castor_tx").await.close().await;
    transaction::exercise(ConnectionConfig::MySql(config(&url, "castor_tx"))).await;
}

#[tokio::test]
async fn a_backup_can_be_run_again() {
    let driver = fixture(&require_mysql!(), "castor_backup").await;
    let script = common::a_backup_can_be_run_again(
        driver.as_ref(),
        &[],
        [
            "CREATE TABLE parent (id INT AUTO_INCREMENT PRIMARY KEY, next INT, at TIMESTAMP NULL, raw BLOB,
               CONSTRAINT `next, one` FOREIGN KEY (next) REFERENCES parent (id) ON DELETE SET NULL);
             CREATE TABLE `a ch``ild` (id INT PRIMARY KEY, parent INT, twice INT GENERATED ALWAYS AS (id * 2) STORED,
               note TEXT, made DATETIME DEFAULT CURRENT_TIMESTAMP, KEY notes (note(5)), FOREIGN KEY (parent) REFERENCES parent (id));
             ALTER TABLE parent ADD child INT, ADD FOREIGN KEY (child) REFERENCES `a ch``ild` (id);
             INSERT INTO parent (at, raw) WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 900)
               SELECT '2026-01-02 03:04:05', X'00FF' FROM n;
             INSERT INTO `a ch``ild` (id, parent, note) VALUES (0, 2, 'it''s \\\\ \n:one;'), (7, NULL, NULL);
             UPDATE parent SET next = id + 1, child = 7 WHERE id < 900;
             CREATE TRIGGER wipe BEFORE INSERT ON parent FOR EACH ROW BEGIN SET NEW.raw = NULL; SET NEW.at = NULL; END;
             CREATE TRIGGER trimmed BEFORE INSERT ON `a ch``ild` FOR EACH ROW SET NEW.note = TRIM(NEW.note);
             CREATE VIEW z_view AS SELECT note FROM `a ch``ild`; CREATE VIEW a_view AS SELECT * FROM z_view;",
            "DROP VIEW a_view, z_view, top_people; SET foreign_key_checks = 0; DROP TABLE people, parent, `a ch``ild`; SET foreign_key_checks = 1",
            "INSERT INTO parent (child) VALUES (0)",
        ],
    )
    .await;
    assert_eq!(script.matches("DELIMITER $$").count(), 1, "{script}");
}

#[tokio::test]
async fn a_failed_script_leaves_no_transaction() {
    let driver = fixture(&require_mysql!(), "castor_failed").await;
    common::a_failed_script_leaves_no_transaction(driver.as_ref(), "START TRANSACTION", "people").await;
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() {
    let driver = fixture(&require_mysql!(), "castor_design").await;
    common::a_design_creates_and_changes_a_table(
        driver.as_ref(),
        None,
        ["VARCHAR(20)", "BIGINT", "varchar(50)"],
    )
    .await;
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() {
    let url = require_mysql!();
    for database in ["castor_copy", "castor_copy2"] {
        fixture(&url, database).await.close().await;
    }
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id INT UNSIGNED AUTO_INCREMENT PRIMARY KEY, big BIGINT UNSIGNED, flag TINYINT(1),
                 kind ENUM('a', 'b'), kinds SET('x', 'y'), made YEAR, at TIMESTAMP(3) NULL, clock TIME, doc JSON, raw BINARY(3),
                 price DECIMAL(30, 10), note TINYTEXT, ratio FLOAT);;
               INSERT INTO castor_copy_own VALUES
                 (1, 18446744073709551615, 1, 'b', 'x,y', 2026, '2026-01-02 03:04:05.678', '12:00:00', '{\"a\": 1}', 'abc',
                  12345678901234567890.0123456789, 'x', 0.5),
                 (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)";
    let config = |database| ConnectionConfig::MySql(config(&url, database));
    transfer::exercise(
        config("castor_copy"),
        None,
        [drop, own],
        Some((config("castor_copy2"), None, drop)),
    )
    .await;
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() {
    let url = require_mysql!();
    for database in ["castor_sync", "castor_sync2"] {
        fixture(&url, database).await.close().await;
    }
    let config = |database| ConnectionConfig::MySql(config(&url, database));
    transfer::match_structures(config("castor_sync"), config("castor_sync2")).await;

    let new = "CREATE TABLE castor_sync_many (id INT UNSIGNED AUTO_INCREMENT PRIMARY KEY, price DECIMAL(9, 2) NOT NULL DEFAULT 0,
          double_price DECIMAL(10, 2) AS (price * 2) STORED, kind ENUM('a', 'b') NOT NULL DEFAULT 'a' COMMENT 'it''s a, b',
          at TIMESTAMP NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP);;
        CREATE TRIGGER castor_sync_t BEFORE INSERT ON castor_sync_many FOR EACH ROW SET NEW.price = 1;;
        CREATE TABLE castor_sync_noted (id INT PRIMARY KEY);;
        CREATE TRIGGER castor_sync_u BEFORE INSERT ON castor_sync_noted FOR EACH ROW BEGIN SET NEW.id = 1; SET NEW.id = 2; END";
    let there =
        "CREATE TABLE castor_sync_many (price DECIMAL(5, 2));; INSERT INTO castor_sync_many VALUES (1)";
    transfer::match_own(config("castor_sync"), config("castor_sync2"), [new, there], &[]).await;
}

#[tokio::test]
async fn invented_rows_fit_their_tables() {
    let url = require_mysql!();
    fixture(&url, "castor_fake").await.close().await;
    transfer::invent(ConnectionConfig::MySql(config(&url, "castor_fake"))).await;
}

#[tokio::test]
async fn routines_are_listed_and_created_again() {
    let driver = fixture(&require_mysql!(), "castor_routines").await;
    routines::routines_are_listed_and_created_again(
        driver.as_ref(),
        &[
            (
                "function add one",
                "CREATE FUNCTION `add one`(a INT) RETURNS INT DETERMINISTIC RETURN a + 1",
                "DROP FUNCTION `add one`",
            ),
            (
                "procedure tidy",
                "CREATE PROCEDURE tidy(IN n INT) BEGIN DECLARE x INT; SET x = n; SELECT x; END",
                "DROP PROCEDURE tidy",
            ),
        ],
    )
    .await
    .expect("routines");
}

#[tokio::test]
async fn a_script_returns_every_result() {
    let driver = fixture(&require_mysql!(), "castor_results").await;
    let change = "UPDATE people SET small = 0";
    common::a_script_returns_every_result(driver.as_ref(), "people", change).await;
    // The answers of a routine cannot be told from the ones of the script.
    let script = "CREATE PROCEDURE two_results() BEGIN SELECT 1; SELECT 2; END; CALL two_results(); SELECT 3";
    let pages = run_all(&driver, script, 10).await.expect("procedure");
    let rows: Vec<_> = pages.iter().flat_map(|page| page.rows.clone()).collect();
    assert_eq!(rows, [1, 2, 3].map(|n| vec![Value::Int(n)]));
    assert_eq!(pages.last().map(|page| (page.result, page.done)), Some((2, true)));
}

#[tokio::test]
async fn users_and_permissions_are_shown() {
    let url = require_mysql!();
    let admin = fixture(&url, "castor_perm").await;
    let clean = "DROP USER IF EXISTS 'castor ana'@'%', 'castor_all'@'%'; DROP ROLE IF EXISTS castor_readers, castor_base";
    permissions::run(admin.as_ref(), clean).await;
    permissions::run(
        admin.as_ref(),
        "CREATE TABLE perm_other (id INT);
         CREATE ROLE castor_readers, castor_base; GRANT castor_base TO castor_readers;
         CREATE USER 'castor ana'@'%' IDENTIFIED BY 'castor-secret', 'castor_all'@'%' IDENTIFIED BY 'castor-secret';
         GRANT castor_readers TO 'castor ana'@'%'; GRANT SELECT ON `castor\\_perm`.* TO castor_base;
         GRANT DELETE ON castor_perm.people TO 'castor ana'@'%';
         GRANT UPDATE (name, small) ON castor_perm.people TO 'castor ana'@'%';
         GRANT INSERT ON *.* TO castor_all",
    )
    .await;
    // MariaDB roles have no host.
    let version = run_all(&admin, "SELECT VERSION()", 1).await.expect("version");
    let maria = version[0].rows[0][0].to_text().contains("MariaDB");
    let role = |name: &str| {
        if maria {
            name.to_owned()
        } else {
            format!("'{name}'@'%'")
        }
    };
    let accounts = permissions::accounts(admin.as_ref(), true).await;
    let ana = permissions::find(&accounts, "'castor ana'@'%'");
    assert!(!ana.role);
    assert_eq!(ana.member_of, [role("castor_readers")]);
    let readers = permissions::find(&accounts, &role("castor_readers"));
    assert!(readers.role);
    assert_eq!(readers.member_of, [role("castor_base")]);
    let ana = [
        "people: SELECT, UPDATE (some columns), DELETE",
        "perm_other: SELECT",
    ];
    permissions::can(admin.as_ref(), "'castor ana'@'%'", &ana).await;
    permissions::can(admin.as_ref(), "'castor_all'@'%'", &["perm_other: INSERT"]).await;

    let mut limited = config(&url, "castor_perm");
    limited.user = "castor ana".into();
    limited.password = Some("castor-secret".into());
    let limited = connect(&ConnectionConfig::MySql(limited)).await.expect("connect");
    let accounts = permissions::accounts(limited.as_ref(), false).await;
    assert!(permissions::find(&accounts, "'castor ana'@'%'").current);
    permissions::can(
        limited.as_ref(),
        "'castor ana'@'%'",
        &["people: UPDATE (some columns), DELETE"],
    )
    .await;
    limited.close().await;
    permissions::run(admin.as_ref(), clean).await;
}
