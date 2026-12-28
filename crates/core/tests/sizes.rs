//! The sizes of tables, and the indexes that no query reads, in every engine.
//!
//! The servers are the ones of the other tests, with the same `CASTORDB_*_URL`
//! variables. Without them, only SQLite and DuckDB run.

use castordb_core::engine::{self, EngineHandle, Event, Request};
use castordb_core::sizes::{self, Size, Sizes, Unused};
use castordb_core::{
    ClickHouseConfig, ConnectionConfig, DbError, DriverKind, LibSqlConfig, MySqlConfig, OracleConfig,
    PostgresConfig, SqlServerConfig,
};
use std::time::Duration;

const ROWS: u64 = 5_000;

struct Database {
    engine: EngineHandle,
    kind: DriverKind,
}

impl Database {
    async fn connect(config: ConnectionConfig) -> Self {
        let kind = config.kind();
        let (engine, mut events) = engine::spawn(100);
        engine.send(Request::Connect(config)).expect("engine");
        loop {
            match events.recv().await.expect("event") {
                Event::Connected { .. } => break,
                Event::ConnectFailed(error) => panic!("{error}"),
                _ => {}
            }
        }
        Self { engine, kind }
    }

    async fn run(&self, statements: &[&str]) {
        for sql in statements {
            let (pages, mut rows) = tokio::sync::mpsc::channel(1);
            let request = Request::Stream {
                sql: (*sql).to_owned(),
                pages,
            };
            self.engine.send(request).expect("engine");
            while let Some(page) = rows.recv().await {
                page.unwrap_or_else(|error| panic!("{error}\n{sql}"));
            }
        }
    }

    async fn read(&self) -> Sizes {
        sizes::read(self.engine.clone(), self.kind).await.expect("sizes")
    }

    /// Servers count the use of an index a moment later.
    async fn read_until_used(&self, index: &str) -> Unused {
        for _ in 0..40 {
            let unused = self.read().await.unused.expect("counted").expect("unused");
            if !names(&unused).contains(&index.to_owned()) {
                return unused;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("{index} is still unused");
    }
}

fn names(unused: &Unused) -> Vec<String> {
    let mut names: Vec<_> = unused
        .indexes
        .iter()
        .map(|index| index.name.to_lowercase())
        .collect();
    names.sort();
    names
}

/// The big table comes first, with a size that fits its rows.
fn big(sizes: &Sizes) -> &Size {
    let position = |name: &str| {
        let found = sizes
            .tables
            .iter()
            .position(|size| size.table.name.eq_ignore_ascii_case(name));
        found.unwrap_or_else(|| panic!("{name} is missing: {sizes:?}"))
    };
    assert!(position("castor big") < position("castor_small"), "{sizes:?}");
    let big = &sizes.tables[position("castor big")];
    let data = big.data.expect("bytes of data");
    assert!((100_000..20_000_000).contains(&data), "{big:?}");
    big
}

fn url(name: &str) -> Option<String> {
    let url = std::env::var(name).ok().filter(|url| !url.is_empty());
    if url.is_none() {
        eprintln!("skipped: set {name} to run this test");
    }
    url
}

const SQLITE: [&str; 6] = [
    "DROP TABLE IF EXISTS \"castor big\"",
    "DROP TABLE IF EXISTS castor_small",
    "CREATE TABLE castor_small (id INTEGER PRIMARY KEY)",
    "CREATE TABLE \"castor big\" (id INTEGER PRIMARY KEY, code INTEGER, note TEXT)",
    "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 5000) \
     INSERT INTO \"castor big\" SELECT n, n, 'a note that takes some room ' || n FROM seq",
    "CREATE INDEX castor_note ON \"castor big\" (note)",
];

#[tokio::test]
async fn sqlite() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("sizes.db");
    std::fs::File::create(&path).expect("file");
    let db = Database::connect(ConnectionConfig::Sqlite { path: path.clone() }).await;
    db.run(&SQLITE).await;
    let sizes = db.read().await;
    let table = big(&sizes);
    assert!(table.indexes > Some(100_000), "{table:?}");
    assert_eq!(table.rows, None);
    assert_eq!(sizes.unused, None);
    // Everything but the page of the schema.
    let total: u64 = sizes.tables.iter().filter_map(Size::total).sum();
    let file = std::fs::metadata(&path).expect("metadata").len();
    assert!(total <= file && total + 8_192 >= file, "{total} of {file}");
}

#[tokio::test]
async fn libsql() -> Result<(), DbError> {
    let Some(url) = url("CASTORDB_LIBSQL_URL") else {
        return Ok(());
    };
    let db = Database::connect(ConnectionConfig::LibSql(LibSqlConfig::from_url(&url)?)).await;
    db.run(&SQLITE).await;
    let sizes = db.read().await;
    assert!(big(&sizes).indexes > Some(100_000), "{sizes:?}");
    assert_eq!(sizes.unused, None);
    db.run(&SQLITE[..2]).await;
    Ok(())
}

#[tokio::test]
async fn duckdb() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("sizes.duckdb");
    drop(duckdb::Connection::open(&path).expect("file"));
    for (path, saved) in [(path.as_path(), true), (":memory:".as_ref(), false)] {
        let db = Database::connect(ConnectionConfig::DuckDb { path: path.into() }).await;
        db.run(&[
            "CREATE SCHEMA \"it's\"",
            "CREATE TABLE castor_small AS SELECT 1 AS id",
            "CREATE TABLE \"it's\".\"castor big\" AS \
             SELECT range AS id, hash(range) AS code, md5(range::VARCHAR) AS note FROM range(200000)",
            "CHECKPOINT",
        ])
        .await;
        let sizes = db.read().await;
        let size = sizes.tables.iter().find(|size| size.table.name == "castor big");
        let size = size.expect("the table");
        assert_eq!(size.rows, Some(200_000));
        assert_eq!(size.data.is_some(), saved, "{sizes:?}");
        if saved {
            big(&sizes);
        }
        assert_eq!(sizes.unused, None);
    }
}

#[tokio::test]
async fn postgres() -> Result<(), DbError> {
    let Some(url) = url("CASTORDB_PG_URL") else {
        return Ok(());
    };
    let db = Database::connect(ConnectionConfig::Postgres(PostgresConfig::from_url(&url)?)).await;
    db.run(&[
        "DROP SCHEMA IF EXISTS castor_sizes CASCADE",
        "CREATE SCHEMA castor_sizes",
        "CREATE TABLE castor_sizes.castor_small (id int PRIMARY KEY)",
        "CREATE TABLE castor_sizes.\"castor big\" (id int PRIMARY KEY, code int UNIQUE, busy int, note text)",
        "INSERT INTO castor_sizes.\"castor big\" \
         SELECT g, g, g, 'a note that takes some room ' || g FROM generate_series(1, 5000) g",
        "CREATE INDEX castor_idle ON castor_sizes.\"castor big\" (note)",
        "CREATE INDEX castor_busy ON castor_sizes.\"castor big\" (busy)",
        "ANALYZE castor_sizes.\"castor big\"",
        "SELECT note FROM castor_sizes.\"castor big\" WHERE busy = 7",
    ])
    .await;
    let mut sizes = db.read().await;
    // Other tests have their own schemas in the same database.
    sizes
        .tables
        .retain(|size| size.table.schema.as_deref() == Some("castor_sizes"));
    let table = big(&sizes);
    assert_eq!(table.rows, Some(ROWS));
    assert!(table.indexes > Some(100_000), "{table:?}");
    let mut unused = db.read_until_used("castor_busy").await;
    assert!(!unused.since.is_empty());
    unused
        .indexes
        .retain(|index| index.table.schema.as_deref() == Some("castor_sizes"));
    assert_eq!(names(&unused), ["castor_idle"]);
    assert!(unused.indexes[0].bytes > Some(100_000), "{unused:?}");
    db.run(&["DROP SCHEMA castor_sizes CASCADE"]).await;
    Ok(())
}

#[tokio::test]
async fn mysql() -> Result<(), DbError> {
    let Some(url) = url("CASTORDB_MYSQL_URL") else {
        return Ok(());
    };
    let mut config = MySqlConfig::from_url(&url)?;
    let admin = Database::connect(ConnectionConfig::MySql(config.clone())).await;
    admin
        .run(&[
            "DROP DATABASE IF EXISTS castor_sizes",
            "CREATE DATABASE castor_sizes",
        ])
        .await;
    config.database = "castor_sizes".into();
    let db = Database::connect(ConnectionConfig::MySql(config)).await;
    db.run(&[
        "CREATE TABLE castor_small (id INT PRIMARY KEY)",
        "INSERT INTO castor_small VALUES (1)",
        "CREATE TABLE `castor big` (id INT PRIMARY KEY, code INT UNIQUE, busy INT, note VARCHAR(100), owner INT, \
         KEY castor_idle (note), KEY castor_busy (busy), KEY castor_link (owner), \
         FOREIGN KEY (owner) REFERENCES castor_small (id))",
        "INSERT INTO `castor big` \
         SELECT n, n, n, CONCAT('a note that takes some room ', n), 1 FROM \
         (SELECT a.d + 10 * b.d + 100 * c.d + 1000 * e.d + 1 AS n FROM \
          (SELECT 0 d UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 \
           UNION SELECT 5 UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) a, \
          (SELECT 0 d UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 \
           UNION SELECT 5 UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) b, \
          (SELECT 0 d UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 \
           UNION SELECT 5 UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) c, \
          (SELECT 0 d UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4) e) numbers",
        "ANALYZE TABLE `castor big`",
        "SELECT note FROM `castor big` WHERE busy = 7",
    ])
    .await;
    let sizes = db.read().await;
    let table = big(&sizes);
    assert!(
        table.rows.is_some_and(|rows| rows.abs_diff(ROWS) < 1_000),
        "{table:?}"
    );
    assert!(table.indexes > Some(100_000), "{table:?}");
    // The one on the foreign key cannot be dropped.
    let unused = db.read_until_used("castor_busy").await;
    assert_eq!(names(&unused), ["castor_idle"]);
    assert_eq!(unused.since.len(), "2026-12-28 09:30".len());
    admin.run(&["DROP DATABASE castor_sizes"]).await;
    Ok(())
}

#[tokio::test]
async fn sql_server() -> Result<(), DbError> {
    let Some(url) = url("CASTORDB_MSSQL_URL") else {
        return Ok(());
    };
    let mut config = SqlServerConfig::from_url(&url)?;
    let admin = Database::connect(ConnectionConfig::SqlServer(config.clone())).await;
    let drop = "IF DB_ID('castor_sizes') IS NOT NULL BEGIN \
                ALTER DATABASE castor_sizes SET SINGLE_USER WITH ROLLBACK IMMEDIATE; \
                DROP DATABASE castor_sizes; END";
    admin.run(&[drop, "CREATE DATABASE castor_sizes"]).await;
    config.database = "castor_sizes".into();
    let db = Database::connect(ConnectionConfig::SqlServer(config)).await;
    db.run(&[
        "CREATE TABLE castor_small (id int PRIMARY KEY)",
        "CREATE TABLE [castor big] (id int PRIMARY KEY, code int UNIQUE, busy int, note varchar(100), body varchar(max))",
        "INSERT INTO [castor big] \
         SELECT TOP 5000 n, n, n, CONCAT('a note that takes some room ', n), NULL FROM \
         (SELECT ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS n FROM sys.all_columns a, sys.all_columns b) numbers",
        "CREATE INDEX castor_idle ON [castor big] (note)",
        "CREATE INDEX castor_busy ON [castor big] (busy)",
        "SELECT note FROM [castor big] WITH (INDEX(castor_busy)) WHERE busy = 7",
    ])
    .await;
    let sizes = db.read().await;
    let table = big(&sizes);
    assert_eq!(table.rows, Some(ROWS));
    assert!(table.indexes > Some(100_000), "{table:?}");
    let unused = db.read_until_used("castor_busy").await;
    assert_eq!(names(&unused), ["castor_idle"]);
    assert!(unused.indexes[0].bytes > Some(100_000), "{unused:?}");
    assert_eq!(unused.since.len(), "2026-12-28 09:30".len());
    admin.run(&[drop]).await;
    Ok(())
}

#[tokio::test]
async fn clickhouse() -> Result<(), DbError> {
    let Some(url) = url("CASTORDB_CLICKHOUSE_URL") else {
        return Ok(());
    };
    let mut config = ClickHouseConfig::from_url(&url)?;
    let admin = Database::connect(ConnectionConfig::ClickHouse(config.clone())).await;
    admin
        .run(&[
            "DROP DATABASE IF EXISTS castor_sizes",
            "CREATE DATABASE castor_sizes",
        ])
        .await;
    config.database = "castor_sizes".into();
    let db = Database::connect(ConnectionConfig::ClickHouse(config)).await;
    db.run(&[
        "CREATE TABLE castor_small (id Int32) ENGINE = MergeTree ORDER BY id",
        "INSERT INTO castor_small VALUES (1)",
        "CREATE TABLE `castor big` (id Int32, note String) ENGINE = MergeTree ORDER BY id",
        "INSERT INTO `castor big` SELECT number, randomPrintableASCII(100) FROM numbers(5000)",
        "CREATE VIEW castor_view AS SELECT * FROM castor_small",
    ])
    .await;
    let sizes = db.read().await;
    assert_eq!(big(&sizes).rows, Some(ROWS));
    assert_eq!(sizes.tables.len(), 2, "{sizes:?}");
    assert_eq!(sizes.unused, None);
    admin.run(&["DROP DATABASE castor_sizes"]).await;
    Ok(())
}

#[tokio::test]
async fn oracle() -> Result<(), DbError> {
    let Some(url) = url("CASTORDB_ORACLE_URL") else {
        return Ok(());
    };
    let mut config = OracleConfig::from_url(&url)?;
    let admin = Database::connect(ConnectionConfig::Oracle(config.clone())).await;
    let drop = "BEGIN EXECUTE IMMEDIATE 'DROP USER castor_sizes CASCADE'; \
                EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -1918 THEN RAISE; END IF; END;";
    admin
        .run(&[
            drop,
            "CREATE USER castor_sizes IDENTIFIED BY \"Castor_db1\" DEFAULT TABLESPACE sysaux \
             QUOTA UNLIMITED ON sysaux",
            "GRANT CREATE SESSION, CREATE TABLE TO castor_sizes",
        ])
        .await;
    config.user = "castor_sizes".into();
    config.password = Some("Castor_db1".into());
    let db = Database::connect(ConnectionConfig::Oracle(config.clone())).await;
    db.run(&[
        "CREATE TABLE castor_small (id NUMBER(10) PRIMARY KEY)",
        "INSERT INTO castor_small VALUES (1)",
        "CREATE TABLE \"castor big\" (id NUMBER(10) PRIMARY KEY, note VARCHAR2(100), body CLOB, \
         owner NUMBER(10) REFERENCES castor_small (id))",
        "INSERT INTO \"castor big\" \
         SELECT LEVEL, 'a note that takes some room ' || LEVEL, 'text', 1 FROM dual CONNECT BY LEVEL <= 5000",
        "CREATE INDEX castor_idle ON \"castor big\" (note)",
        "CREATE INDEX castor_link ON \"castor big\" (owner)",
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS(USER, '\"castor big\"'); END;",
    ])
    .await;
    // The sizes do not need the role that the use of the indexes does.
    let sizes = db.read().await;
    let table = big(&sizes);
    assert_eq!(table.rows, Some(ROWS));
    assert!(table.indexes > Some(100_000), "{table:?}");
    let refused = sizes.unused.expect("counted").expect_err("no permission");
    assert!(refused.contains("ORA-00942"), "{refused}");

    admin.run(&["GRANT SELECT_CATALOG_ROLE TO castor_sizes"]).await;
    // A session has the roles it began with.
    let db = Database::connect(ConnectionConfig::Oracle(config)).await;
    let unused = db.read().await.unused.expect("counted").expect("unused");
    // The one on the foreign key avoids locks.
    assert_eq!(names(&unused), ["castor_idle"]);
    assert!(unused.indexes[0].bytes > Some(100_000), "{unused:?}");
    Ok(())
}
