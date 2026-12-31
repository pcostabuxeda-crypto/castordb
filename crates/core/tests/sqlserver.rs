//! End-to-end tests of the SQL Server driver.
//!
//! They need a server and are skipped unless `CASTORDB_MSSQL_URL` is set, e.g.:
//!
//! ```sh
//! docker run -d --name castordb-mssql -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Castor_db1 \
//!     -p 127.0.0.1:51433:1433 mcr.microsoft.com/mssql/server:2022-latest
//! CASTORDB_MSSQL_URL=sqlserver://sa:Castor_db1@127.0.0.1:51433/master cargo test -p castordb-core
//! ```
//!
//! The login must be able to create databases: each test works in its own
//! database, so tests can run in parallel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::{
    connect, ConnectionConfig, DatabaseDriver, DbError, DriverKind, Page, QueryOptions, SqlServerConfig,
    SslMode, TableKind, TableRef, Value,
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
async fn named_instances_fail_before_opening_an_ssh_tunnel() {
    use castordb_core::{SshAuth, SshConfig};
    let mut config = SqlServerConfig::from_url(r"mssql://db\SHOP/master").unwrap();
    config.ssh = Some(SshConfig {
        host: "invalid.invalid".into(),
        user: "test".into(),
        port: 22,
        auth: SshAuth::Password(String::new()),
        host_key: None,
    });
    let result = connect(&ConnectionConfig::SqlServer(config)).await;
    assert!(
        matches!(result, Err(DbError::InvalidConfig(msg)) if msg.contains("SSH") && msg.contains("TCP port"))
    );
}

fn mssql_url() -> Option<String> {
    std::env::var("CASTORDB_MSSQL_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

/// Returns the server URL, or skips the test when none is configured.
macro_rules! require_mssql {
    () => {
        match mssql_url() {
            Some(url) => url,
            None => {
                eprintln!("skipped: set CASTORDB_MSSQL_URL to run SQL Server tests");
                return;
            }
        }
    };
}

fn config(url: &str, database: &str) -> SqlServerConfig {
    let mut config =
        SqlServerConfig::from_url(url).expect("CASTORDB_MSSQL_URL must be a valid sqlserver:// URL");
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

/// Recreates `database` with a `dbo.people` table (ROWS rows covering the
/// common types) and a view, and returns a driver connected to it.
async fn fixture(url: &str, database: &str) -> Arc<dyn DatabaseDriver> {
    let admin = connect(&ConnectionConfig::SqlServer(config(url, "master")))
        .await
        .expect("connect");
    let recreate = format!(
        "IF DB_ID('{database}') IS NOT NULL BEGIN \
           ALTER DATABASE [{database}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{database}]; \
         END; CREATE DATABASE [{database}]"
    );
    run_all(&admin, &recreate, 10).await.expect("create database");
    admin.close().await;
    let driver = connect(&ConnectionConfig::SqlServer(config(url, database)))
        .await
        .expect("connect");
    run_all(
        &driver,
        "CREATE TABLE people (
             id INT PRIMARY KEY,
             name NVARCHAR(100) NOT NULL,
             score DECIMAL(10, 2),
             active BIT,
             ratio FLOAT,
             small SMALLINT,
             avatar VARBINARY(16),
             created_at DATETIME2(0),
             big BIGINT,
             born DATE,
             uid UNIQUEIDENTIFIER
         )",
        10,
    )
    .await
    .expect("create table");
    // CREATE VIEW must be alone in its batch.
    run_all(
        &driver,
        "CREATE VIEW top_people AS SELECT * FROM people WHERE score > 100",
        10,
    )
    .await
    .expect("create view");
    let digits = format!(
        "({})",
        (0..10)
            .map(|d| format!("SELECT {d} AS d"))
            .collect::<Vec<_>>()
            .join(" UNION ALL ")
    );
    let insert = format!(
        "INSERT INTO people
         SELECT n, CONCAT('person ', n), n * 0.5, CASE WHEN n % 2 = 0 THEN 1 ELSE 0 END, n / 4.0, n % 100,
                CASE WHEN n = 1 THEN 0xCAFE END,
                DATEADD(HOUR, n, CAST('2026-01-01' AS DATETIME2(0))),
                CASE WHEN n = 1 THEN 9223372036854775807 ELSE n END,
                DATEADD(DAY, n, CAST('2000-01-01' AS DATE)),
                CASE WHEN n = 1 THEN '6F9619FF-8B86-D011-B42D-00C04FC964FF' END
         FROM (SELECT a.d + 10 * b.d + 100 * c.d + 1000 * e.d + 1 AS n
               FROM {digits} a, {digits} b, {digits} c, {digits} e) g
         WHERE n <= {ROWS}"
    );
    let pages = run_all(&driver, &insert, 100).await.expect("insert");
    assert_eq!(pages.last().expect("last page").rows_affected, Some(ROWS as u64));
    driver
}

fn people() -> TableRef {
    TableRef {
        schema: Some("dbo".into()),
        name: "people".into(),
    }
}

#[tokio::test]
async fn introspection_lists_tables_views_and_columns() {
    let driver = fixture(&require_mssql!(), "castor_intro").await;
    let tables = driver.list_tables().await.expect("tables");
    let found: Vec<_> = tables
        .iter()
        .map(|t| (t.table.schema.as_deref(), t.table.name.as_str(), t.kind))
        .collect();
    assert_eq!(
        found,
        [
            (Some("dbo"), "people", TableKind::Table),
            (Some("dbo"), "top_people", TableKind::View)
        ]
    );
    let columns = driver.list_columns(&people()).await.expect("columns");
    assert_eq!(columns.len(), 11);
    assert!(columns[0].primary_key && !columns[0].nullable);
    assert_eq!(columns[1].data_type, "nvarchar(100)");
    assert_eq!(columns[2].data_type, "decimal(10,2)");
    assert!(columns[2].nullable && !columns[2].primary_key);
}

#[tokio::test]
async fn results_arrive_in_pages_with_decoded_types() {
    let driver = fixture(&require_mssql!(), "castor_pages").await;
    let pages = run_all(&driver, "SELECT * FROM people ORDER BY id", 500)
        .await
        .expect("run");
    assert_eq!(pages.len(), 3);
    assert_eq!(pages.iter().map(|p| p.rows.len()).sum::<usize>(), ROWS as usize);
    let types: Vec<_> = pages[0].columns.iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(&types[..3], ["int", "nvarchar", "decimal"]);
    let first = &pages[0].rows[0];
    assert_eq!(first[0], Value::Int(1));
    assert_eq!(first[1], Value::Text("person 1".into()));
    assert_eq!(first[2], Value::Text("0.50".into()));
    assert_eq!(first[3], Value::Bool(false));
    assert_eq!(first[4], Value::Float(0.25));
    assert_eq!(first[5], Value::Int(1));
    assert_eq!(first[6], Value::Bytes(vec![0xca, 0xfe]));
    assert_eq!(first[7], Value::Text("2026-01-01 01:00:00".into()));
    assert_eq!(first[8], Value::Int(i64::MAX));
    assert_eq!(first[9], Value::Text("2000-01-02".into()));
    assert_eq!(
        first[10],
        Value::Text("6F9619FF-8B86-D011-B42D-00C04FC964FF".into())
    );
    assert_eq!(pages[0].rows[1][6], Value::Null);
    assert!(pages.last().expect("last").done);

    // The count is the last statement's: TDS row counts are only read through @@ROWCOUNT.
    let pages = run_all(
        &driver,
        "UPDATE people SET small = 0 WHERE id <= 10; DELETE FROM people WHERE id = 1",
        10,
    )
    .await
    .expect("dml");
    assert_eq!(pages.last().expect("last").rows_affected, Some(1));
    let empty = run_all(&driver, "SELECT id, name FROM people WHERE id < 0", 10)
        .await
        .expect("empty");
    assert_eq!(empty[0].columns.len(), 2);
    assert!(empty[0].rows.is_empty());
    let error = run_all(&driver, "SELECT * FROM missing_table", 10)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Invalid object name"), "{error}");
    // Variables live for the batch.
    let pages = run_all(
        &driver,
        "DECLARE @n INT = 7; SELECT @n AS n; SELECT 2 AS other",
        10,
    )
    .await
    .expect("batch");
    assert_eq!(pages[0].rows, [vec![Value::Int(7)]]);
    assert_eq!(pages[1].rows, [vec![Value::Int(2)]]);
}

#[tokio::test]
async fn read_only_blocks_writes_but_preserves_browsing() -> Result<(), DbError> {
    let Some(url) = mssql_url() else { return Ok(()) };
    let _writer = fixture(&url, "castor_safe").await;
    let config = ConnectionConfig::SqlServer(config(&url, "castor_safe"));
    let driver = castordb_core::driver::connect_with_access(&config, true).await?;
    assert_eq!(
        run_all(&driver, "SELECT 1", 10).await?[0].rows,
        [vec![Value::Int(1)]]
    );
    // One statement to our lexer, two (or a write) to the server.
    for sql in [
        "SELECT 1 COMMIT",
        "SELECT name INTO copied FROM people",
        "SELECT 1 DELETE FROM people",
    ] {
        let error = run_all(&driver, sql, 10).await.unwrap_err();
        assert!(matches!(error, DbError::ReadOnly), "{sql}: {error}");
    }
    common::exercise_read_only(driver.as_ref(), Some("dbo".into())).await
}

#[tokio::test]
async fn transactional_grid_edits() {
    let driver = fixture(&require_mssql!(), "castor_edit").await;
    common::exercise_edits(driver.as_ref(), Some("dbo".into())).await;
}

#[tokio::test]
async fn browse_uses_typed_predicates_and_literal_search() {
    use castordb_core::browse::{Browse, Operator, Sort};
    let driver = fixture(&require_mssql!(), "castor_browse").await;
    let page = run_all(&driver, "SELECT TOP 1 * FROM people", 500).await.unwrap();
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
    let sql = |v: &Browse| v.sql(&people(), DriverKind::SqlServer, &page[0].columns).unwrap();
    let pages = run_all(&driver, &sql(&view), 500).await.unwrap();
    assert_eq!(pages[0].rows.len(), 4);
    assert_eq!(pages[0].rows[0][0], Value::Int(1234));
    view.search = "' OR 1=1 --".into();
    assert!(run_all(&driver, &sql(&view), 500).await.unwrap()[0]
        .rows
        .is_empty());
    let preview = people().preview_sql_for(DriverKind::SqlServer);
    let rows: usize = run_all(&driver, &preview, 500)
        .await
        .unwrap()
        .iter()
        .map(|p| p.rows.len())
        .sum();
    assert_eq!(rows, ROWS as usize);
}

#[tokio::test]
async fn explain_reports_estimates_without_executing_writes() -> Result<(), DbError> {
    use castordb_core::plan::Access;
    let Some(url) = mssql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_explain").await;
    let plan = driver.explain("SELECT * FROM people WHERE id = 1").await?;
    assert!(plan.iter().any(|step| step.access == Access::Index), "{plan:?}");
    assert!(plan[0].cost.is_some() && plan[0].rows.is_some());
    let plan = driver.explain("SELECT * FROM people WHERE name = N'x'").await?;
    assert!(plan.iter().any(|step| step.access == Access::Scan), "{plan:?}");
    driver.explain("DELETE FROM people").await?;
    assert!(driver.explain("SELECT 1; DELETE FROM people").await.is_err());
    let pages = run_all(&driver, "SELECT COUNT(*) FROM people", 10).await?;
    assert_eq!(pages[0].rows[0][0], Value::Int(ROWS));
    Ok(())
}

#[tokio::test]
async fn foreign_keys_lead_to_their_rows() -> Result<(), DbError> {
    let Some(url) = mssql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_references").await;
    run_all(&driver, "CREATE SCHEMA geo", 10).await?;
    common::exercise_references(driver.as_ref(), Some("dbo".into()), Some("geo".into())).await
}

#[tokio::test]
async fn schema_and_compare_follow_foreign_keys() -> Result<(), DbError> {
    use castordb_core::schema::compare::{compare, Kind};
    let Some(url) = mssql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_compare").await;
    let before = driver.schema().await?;
    run_all(
        &driver,
        "ALTER TABLE people ADD manager_id INT REFERENCES people(id); \
         ALTER TABLE people ALTER COLUMN name NVARCHAR(100) NULL",
        10,
    )
    .await?;
    let after = driver.schema().await?;
    let changes = compare((&before, driver.kind()), (&after, driver.kind()));
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0].kind(), Kind::Added);
    assert!(changes[0]
        .after
        .as_deref()
        .is_some_and(|s| s.contains("dbo.people.id")));
    assert_eq!(changes[1].kind(), Kind::Changed);
    Ok(())
}

#[tokio::test]
async fn wrong_password_is_reported() {
    let url = require_mssql!();
    let mut bad = config(&url, "master");
    bad.password = Some("definitely-wrong".into());
    let error = connect(&ConnectionConfig::SqlServer(bad))
        .await
        .err()
        .expect("must fail");
    let message = error.to_string();
    assert!(message.contains("Login failed"), "{message}");
    assert!(!message.contains("definitely-wrong"));
}

#[tokio::test]
async fn cancel_stops_the_query_on_the_server() {
    let driver = fixture(&require_mssql!(), "castor_cancel").await;
    let marker = "castordb_cancel_test";
    let options = QueryOptions::new(100);
    let cancel = options.cancel.clone();
    let mut cursor = driver.execute(format!("WAITFOR DELAY '00:00:30'; SELECT '{marker}'"), options);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = Instant::now();
    cancel.cancel();
    let result = cursor.next_page().await;
    assert!(matches!(result, Err(DbError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    // The attention must stop the server-side batch well before 30 s.
    let probe = format!(
        "SELECT COUNT(*) FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t \
         WHERE t.text LIKE '%{marker}''%' AND r.session_id <> @@SPID"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pages = run_all(&driver, &probe, 10).await.expect("probe");
        if pages[0].rows[0][0] == Value::Int(0) {
            break;
        }
        assert!(Instant::now() < deadline, "server batch still running");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// CSV import inserts every row in one transaction: a new table gets the
/// detected types, and a row the server rejects rolls back every row.
/// The container signs its own certificate, so nobody can vouch for it.
#[tokio::test]
async fn verify_full_refuses_a_self_signed_certificate() {
    let url = require_mssql!();
    let mut config = config(&url, "master");
    config.ssl_mode = SslMode::VerifyFull;
    let error = connect(&ConnectionConfig::SqlServer(config)).await.err();
    assert!(matches!(error, Some(DbError::Certificate(_))), "{error:?}");
}

#[tokio::test]
async fn csv_import_inserts_rows_and_rolls_back_on_error() {
    use castordb_core::import::{self, ImportColumn, ImportPlan};
    use tokio_util::sync::CancellationToken;

    let driver = fixture(&require_mssql!(), "castor_csv").await;
    run_all(
        &driver,
        "CREATE TABLE scores (who NVARCHAR(100) NOT NULL, points INT, CONSTRAINT points_check CHECK (points < 5000))",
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
            schema: Some("dbo".into()),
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
        "SELECT COUNT(*), SUM(CAST(active AS INT)), MIN(name), COUNT(note), MAX(born) FROM [Imported]",
        10,
    )
    .await
    .expect("check");
    assert_eq!(pages[0].rows[0][0], Value::Int(ROWS));
    assert_eq!(pages[0].rows[0][1], Value::Int(ROWS / 2));
    assert_eq!(pages[0].rows[0][2], Value::Text("person \"1\"".into()));
    assert_eq!(pages[0].rows[0][4], Value::Text("2000-01-28".into()));

    // Existing table, two mapped columns; the last row breaks the CHECK.
    std::fs::write(&csv, format!("{text}5000;late;1.5;true;2000-01-01;\n")).expect("write csv");
    let into_scores = ImportPlan {
        table: TableRef {
            schema: Some("dbo".into()),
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

    // A failed import into a new table leaves no table behind.
    let failed = ImportPlan {
        table: TableRef {
            schema: Some("dbo".into()),
            name: "half".into(),
        },
        create: true,
        columns: vec![ImportColumn {
            source: 0,
            name: "points".into(),
            kind: import::ColumnType::Boolean,
        }],
        ..into_scores_plan(&csv)
    };
    assert!(
        import::import_file(Arc::clone(&driver), failed, CancellationToken::new(), |_| {})
            .await
            .is_err()
    );
    let tables = driver.list_tables().await.expect("tables");
    assert!(!tables.iter().any(|t| t.table.name == "half"));
}

fn into_scores_plan(csv: &std::path::Path) -> castordb_core::import::ImportPlan {
    castordb_core::import::ImportPlan {
        path: csv.to_path_buf(),
        options: castordb_core::import::Options {
            delimiter: b';',
            has_header: true,
            sheet: 0,
        },
        table: people(),
        create: false,
        columns: Vec::new(),
    }
}

#[tokio::test]
async fn excel_and_parquet_export_keep_types_unicode_and_nulls() {
    let driver = fixture(&require_mssql!(), "castor_export").await;
    common::export_keeps_types(driver.as_ref(), "SELECT 1 AS id, N'Café ☕ 東京' AS name, CAST(2.5 AS FLOAT) AS score, NULL AS missing, '=1+1' AS formula UNION ALL SELECT 2, N'second', -1.25, NULL, '@sum' ORDER BY id").await;
}

#[tokio::test]
async fn query_parameters_keep_their_values() {
    let driver = fixture(&require_mssql!(), "castor_params").await;
    common::parameters_keep_values(driver.as_ref()).await;
}

#[tokio::test]
async fn structure_can_be_run_again() -> Result<(), DbError> {
    let Some(url) = mssql_url() else { return Ok(()) };
    let driver = fixture(&url, "castor_structure").await;
    let structure = common::exercise_structure(
        driver.as_ref(),
        Some("dbo".into()),
        "seq BIGINT IDENTITY(5, 2), body NVARCHAR(MAX), title NVARCHAR(40), at DATETIME2(3) DEFAULT GETDATE(), \
         total AS (price * 2) PERSISTED, raw VARBINARY(16) NOT NULL,",
        Some((
            "CREATE TRIGGER st_log ON {s} AFTER INSERT, UPDATE AS SET NOCOUNT ON; SELECT 1",
            "AFTER INSERT, UPDATE",
        )),
    )
    .await?;
    assert!(structure.rebuilt);
    for part in [
        "[seq] bigint IDENTITY(5, 2) NOT NULL",
        "[body] nvarchar(max) NULL",
        "[title] nvarchar(40) NULL",
        "[at] datetime2(3) CONSTRAINT",
        "PERSISTED",
        "[raw] varbinary(16) NOT NULL",
        "UNIQUE NONCLUSTERED INDEX [st_name]",
    ] {
        assert!(structure.sql.contains(part), "{part}\n{}", structure.sql);
    }
    run_all(
        &driver,
        "CREATE INDEX st_more ON [st Shops] (area DESC) INCLUDE (name) WHERE area > 1",
        10,
    )
    .await?;
    let table = TableRef {
        schema: Some("dbo".into()),
        name: "st Shops".into(),
    };
    let structure = driver.structure(&table).await?;
    let index = structure.indexes.iter().find(|index| index.name == "st_more");
    assert_eq!(
        index.map(|index| index.detail.as_str()),
        Some("NONCLUSTERED (area DESC) INCLUDE (name) WHERE ([area]>(1))")
    );
    Ok(())
}

#[tokio::test]
async fn insert_export_rebuilds_the_table() {
    let driver = fixture(&require_mssql!(), "castor_insert").await;
    let columns = "(id INT IDENTITY PRIMARY KEY, [na]]me] NVARCHAR(MAX), score FLOAT, price DECIMAL(20,4), cash MONEY, \
                   raw VARBINARY(9), day DATE, at DATETIME2, old DATETIME, zone DATETIMEOFFSET, flag BIT, \
                   who UNIQUEIDENTIFIER, doc XML, never DATE, blank VARBINARY(9), nothing XML)";
    common::inserts_rebuild_a_table(
        driver.as_ref(),
        &format!(
            "CREATE TABLE dbo.source {columns}; CREATE TABLE dbo.copy {columns};
             INSERT INTO dbo.source VALUES
               (N'O''Neil \\' + NCHAR(10) + N'☕ \\' + NCHAR(13) + NCHAR(10) + N'end\\', 0.1, 12345.6789, 1.5, 0x00FF,
                '2026-01-02', '2026-01-02 03:04:05.6789012', '2026-01-02T03:04:05.997', '2026-01-02 03:04:05 +02:00', 1,
                '00000000-0000-0000-0000-000000000001', '<a b=\"1\">x</a>', NULL, NULL, NULL),
               (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (N'', 1e300, -1, -2, 0x, '0001-01-01', '0001-01-01', '1753-01-01', '0001-01-01', 0, NULL, '', NULL, NULL, NULL);
             DELETE FROM dbo.source WHERE id = 1; SET IDENTITY_INSERT dbo.source ON;
             INSERT INTO dbo.source (id, [na]]me]) VALUES (900, N'after a gap \\' + NCHAR(10) + N'x');
             SET IDENTITY_INSERT dbo.source OFF;"
        ),
        TableRef { schema: Some("dbo".into()), name: "copy".into() },
    )
    .await;
}

#[tokio::test]
async fn a_running_query_is_listed_and_stopped() {
    let driver = fixture(&require_mssql!(), "castor_activity").await;
    common::a_running_query_is_listed_and_stopped(
        driver.as_ref(),
        "WAITFOR DELAY '00:00:30' /* castor_slow */",
    )
    .await;
}

#[tokio::test]
async fn rows_match_another_engine() {
    let config = SqlServerConfig::from_url(&require_mssql!()).expect("url");
    let types = [
        "BIT",
        "DECIMAL(9, 2)",
        "DATETIME2",
        "DATE",
        "UNIQUEIDENTIFIER",
        "FLOAT",
    ];
    common::rows_match_another_engine(ConnectionConfig::SqlServer(config), Some("dbo"), types, "").await;
}

#[tokio::test]
async fn transactions() {
    let url = require_mssql!();
    fixture(&url, "castor_tx").await.close().await;
    transaction::exercise(ConnectionConfig::SqlServer(config(&url, "castor_tx"))).await;
}

#[tokio::test]
async fn a_backup_can_be_run_again() {
    let driver = fixture(&require_mssql!(), "castor_backup").await;
    common::a_backup_can_be_run_again(
        driver.as_ref(),
        &[],
        [
            "CREATE TABLE parent (id INT IDENTITY PRIMARY KEY, next INT REFERENCES parent, raw VARBINARY(4), version ROWVERSION);
             ALTER TABLE parent DROP COLUMN version;
             EXEC('CREATE SCHEMA [it''s]');
             CREATE TABLE [it's].[a child] (id INT PRIMARY KEY, parent INT REFERENCES parent, twice AS (id * 2),
               note NVARCHAR(40) DEFAULT N'x', price DECIMAL(9, 2));
             ALTER TABLE parent ADD child INT REFERENCES [it's].[a child];
             CREATE INDEX notes ON [it's].[a child] (note) WHERE note IS NOT NULL;
             EXEC('INSERT INTO parent (raw) SELECT TOP 1500 0x00FF FROM sys.all_columns;
             INSERT INTO [it''s].[a child] (id, parent, note, price) VALUES (7, 2, N''it''''s ☕'', 1.5), (8, NULL, NULL, NULL);
             UPDATE parent SET next = id + 1, child = 7 WHERE id < 1500;');
             EXEC('CREATE TRIGGER [it''s].wipe ON [it''s].[a child] AFTER INSERT AS UPDATE parent SET raw = NULL; SELECT ''a''');
             EXEC('CREATE VIEW z_view AS SELECT note FROM [it''s].[a child] WHERE note <> ''y''');
             EXEC('CREATE VIEW a_view AS SELECT * FROM z_view');",
            "DROP VIEW a_view, z_view, top_people; DROP TABLE people; DECLARE @sql NVARCHAR(MAX) = '';
             SELECT @sql += 'ALTER TABLE parent DROP CONSTRAINT ' + QUOTENAME(name) + ';' FROM sys.foreign_keys
             WHERE parent_object_id = OBJECT_ID('parent'); EXEC(@sql);
             DROP TABLE [it's].[a child]; DROP TABLE parent; DROP SCHEMA [it's]",
            "INSERT INTO parent (child) VALUES (7)",
        ],
    )
    .await;
}

#[tokio::test]
async fn a_failed_script_leaves_no_transaction() {
    let driver = fixture(&require_mssql!(), "castor_failed").await;
    common::a_failed_script_leaves_no_transaction(driver.as_ref(), "BEGIN TRANSACTION", "people").await;
}

#[tokio::test]
async fn a_design_creates_and_changes_a_table() {
    let driver = fixture(&require_mssql!(), "castor_design").await;
    common::a_design_creates_and_changes_a_table(
        driver.as_ref(),
        Some("dbo".into()),
        ["NVARCHAR(20)", "BIGINT", "nvarchar(50)"],
    )
    .await;
}

#[tokio::test]
async fn tables_go_to_another_engine_and_back() {
    let url = require_mssql!();
    for database in ["castor_copy", "castor_copy2"] {
        fixture(&url, database).await.close().await;
    }
    let drop = "DROP TABLE IF EXISTS castor_copy_a_child;; DROP TABLE IF EXISTS castor_copy_parent;; DROP TABLE IF EXISTS castor_copy_own";
    let own = "CREATE TABLE castor_copy_own (id INT IDENTITY PRIMARY KEY, tiny TINYINT, cash MONEY, at DATETIMEOFFSET(3),
                 old DATETIME, small SMALLDATETIME, clock TIME(3), code NCHAR(3), doc XML, raw VARBINARY(9), who UNIQUEIDENTIFIER,
                 price DECIMAL(30, 10), note TEXT, ratio REAL);;
               SET IDENTITY_INSERT castor_copy_own ON;
               INSERT INTO castor_copy_own (id, tiny, cash, at, old, small, clock, code, doc, raw, who, price, note, ratio) VALUES
                 (1, 255, 12.3456, '2026-01-02 03:04:05.678 +05:30', '2026-01-02 03:04:05.997', '2026-01-02 03:04', '03:04:05.678',
                  N'ñ', '<a/>', 0x00FF, '0a000000-0000-0000-0000-00000000000b', 12345678901234567890.0123456789, 'x', 0.5),
                 (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
               SET IDENTITY_INSERT castor_copy_own OFF";
    let config = |database| ConnectionConfig::SqlServer(config(&url, database));
    let other = (config("castor_copy2"), Some("dbo"), drop);
    transfer::exercise(config("castor_copy"), Some("dbo"), [drop, own], Some(other)).await;
}

#[tokio::test]
async fn a_script_gives_a_database_the_tables_of_another() {
    let url = require_mssql!();
    for database in ["castor_sync", "castor_sync2"] {
        fixture(&url, database).await.close().await;
    }
    let config = |database| ConnectionConfig::SqlServer(config(&url, database));
    transfer::match_structures(config("castor_sync"), config("castor_sync2")).await;

    let new = "CREATE SCHEMA shop;; CREATE TABLE shop.castor_sync_places (a INT, b INT, CONSTRAINT castor_sync_ab PRIMARY KEY (a, b));;
        CREATE TABLE castor_sync_many (id INT IDENTITY PRIMARY KEY, a INT, b INT, price DECIMAL(9, 2) NOT NULL DEFAULT 0,
          double_price AS (price * 2), version ROWVERSION,
          FOREIGN KEY (a, b) REFERENCES shop.castor_sync_places (a, b) ON DELETE SET NULL);;
        CREATE TRIGGER castor_sync_t ON castor_sync_many AFTER INSERT AS SELECT 1";
    let there = "CREATE TABLE castor_sync_many (a INT, price DECIMAL(5, 2));; INSERT INTO castor_sync_many VALUES (NULL, 1)";
    transfer::match_own(config("castor_sync"), config("castor_sync2"), [new, there], &[]).await;
}

#[tokio::test]
async fn invented_rows_fit_their_tables() {
    let url = require_mssql!();
    fixture(&url, "castor_fake").await.close().await;
    transfer::invent(ConnectionConfig::SqlServer(config(&url, "castor_fake"))).await;
}

#[tokio::test]
async fn routines_are_listed_and_created_again() {
    let driver = fixture(&require_mssql!(), "castor_routines").await;
    routines::routines_are_listed_and_created_again(
        driver.as_ref(),
        &[
            (
                "function dbo.add one",
                "CREATE FUNCTION dbo.[add one](@a int) RETURNS int AS BEGIN SET @a = @a + 1; RETURN @a; END",
                "DROP FUNCTION dbo.[add one]",
            ),
            (
                "procedure dbo.tidy",
                "-- Tidies up; nothing else.\nCREATE PROCEDURE dbo.tidy AS SELECT 1; SELECT 2",
                "DROP PROCEDURE dbo.tidy",
            ),
        ],
    )
    .await
    .expect("routines");
}

#[tokio::test]
async fn a_script_returns_every_result() {
    let driver = fixture(&require_mssql!(), "castor_results").await;
    let change = "UPDATE people SET small = 0";
    common::a_script_returns_every_result(driver.as_ref(), "people", change).await;
}

#[tokio::test]
async fn users_and_permissions_are_shown() {
    let url = require_mssql!();
    let admin = fixture(&url, "castor_perm").await;
    // The server takes a moment to forget a connection that has just closed.
    let clean = "DECLARE @n INT = 0;
         WHILE SUSER_ID('castor ana') IS NOT NULL AND @n < 50 BEGIN
           BEGIN TRY DROP LOGIN [castor ana] END TRY
           BEGIN CATCH WAITFOR DELAY '00:00:00.1' END CATCH;
           SET @n = @n + 1;
         END";
    permissions::run(admin.as_ref(), clean).await;
    for sql in [
        "CREATE LOGIN [castor ana] WITH PASSWORD = 'Castor-secret-1'",
        "CREATE USER [castor ana] FOR LOGIN [castor ana]; CREATE USER castor_bob WITHOUT LOGIN",
        "CREATE ROLE castor_readers; CREATE ROLE castor_base; ALTER ROLE castor_base ADD MEMBER castor_readers;
         ALTER ROLE castor_readers ADD MEMBER [castor ana]; ALTER ROLE db_datareader ADD MEMBER castor_bob;
         ALTER ROLE db_ddladmin ADD MEMBER castor_bob",
        "CREATE SCHEMA other AUTHORIZATION castor_bob",
        "CREATE TABLE other.perm_other (id INT); CREATE TABLE perm_secret (id INT)",
        "GRANT SELECT ON SCHEMA::dbo TO castor_base; DENY SELECT ON perm_secret TO castor_readers;
         GRANT UPDATE ON people (name, small) TO [castor ana]; GRANT DELETE ON people TO public;
         DENY SELECT ON perm_secret TO castor_bob",
    ] {
        permissions::run(admin.as_ref(), sql).await;
    }
    let mut limited = config(&url, "castor_perm");
    limited.user = "castor ana".into();
    limited.password = Some("Castor-secret-1".into());
    let limited = connect(&ConnectionConfig::SqlServer(limited))
        .await
        .expect("connect");
    let accounts = permissions::accounts(admin.as_ref(), true).await;
    let ana = permissions::find(&accounts, "castor ana");
    assert_eq!(
        (ana.role, ana.member_of.as_slice()),
        (false, ["castor_readers".to_owned()].as_slice())
    );
    assert!(permissions::find(&accounts, "castor_readers").role);
    assert_eq!(
        permissions::find(&accounts, "castor_bob").member_of,
        ["db_datareader", "db_ddladmin"]
    );
    let ana = [
        "people: SELECT, UPDATE (some columns), DELETE",
        "perm_secret: ",
        "perm_other: ",
    ];
    permissions::can(admin.as_ref(), "castor ana", &ana).await;
    let everything = "SELECT, INSERT, UPDATE, DELETE, REFERENCES, ALTER";
    let bob = [
        "people: SELECT, DELETE, ALTER",
        "perm_secret: ALTER",
        &format!("perm_other: {everything}"),
    ];
    permissions::can(admin.as_ref(), "castor_bob", &bob).await;
    permissions::can(admin.as_ref(), "dbo", &[&format!("perm_secret: {everything}")]).await;

    let accounts = permissions::accounts(limited.as_ref(), false).await;
    assert!(permissions::find(&accounts, "castor ana").current);
    permissions::can(limited.as_ref(), "castor ana", &ana[..1]).await;
    limited.close().await;
    permissions::run(admin.as_ref(), clean).await;
}
