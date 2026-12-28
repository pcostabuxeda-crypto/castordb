//! Exercise the shipped entry point, including redirected stderr on Windows.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn db() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    // An empty existing file is a valid, empty SQLite database.
    fs::write(dir.path().join("shop.db"), []).unwrap();
    dir
}

fn export(dir: &Path, args: &[&str], success: bool) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_castordb"))
        .current_dir(dir)
        .arg("export")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr.is_empty(), success);
    output
}

#[test]
fn export_streams_more_than_one_page_and_accepts_utf8_files() {
    let dir = db();
    let path = dir.path();
    fs::write(path.join("consulta amb espais.sql"),
        "\u{feff}-- Export all pages\nWITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 1203) SELECT i FROM n;").unwrap();
    export(
        path,
        &[
            "shop.db",
            "--file",
            "consulta amb espais.sql",
            "--output",
            "dades à.CSV",
        ],
        true,
    );
    let csv = fs::read_to_string(path.join("dades à.CSV")).unwrap();
    assert_eq!(csv.lines().count(), 1204);
    assert_eq!(csv.lines().next(), Some("i"));
    assert_eq!(csv.lines().last(), Some("1203"));
}

#[test]
fn the_extension_selects_the_writer() {
    let dir = db();
    let path = dir.path();
    for file in ["out.json", "out.jsonl", "out.ndjson", "out.xlsx", "out.parquet"] {
        export(
            path,
            &[
                "shop.db",
                "--output",
                file,
                "--query",
                "-- rows\nSELECT 7 AS n UNION ALL SELECT 8",
            ],
            true,
        );
        let bytes = fs::read(path.join(file)).unwrap();
        match file {
            "out.json" => assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                serde_json::json!([{"n":7},{"n":8}])
            ),
            "out.xlsx" => assert!(bytes.starts_with(b"PK\x03\x04")),
            "out.parquet" => assert!(bytes.starts_with(b"PAR1") && bytes.ends_with(b"PAR1")),
            _ => {
                let rows = std::str::from_utf8(&bytes)
                    .unwrap()
                    .lines()
                    .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(rows, [serde_json::json!({"n":7}), serde_json::json!({"n":8})]);
            }
        }
    }
}

#[test]
fn force_does_not_destroy_the_old_file_on_failure_or_touch_a_sibling_part_file() {
    let dir = db();
    let path = dir.path();
    let output = path.join("data.csv");
    let part = path.join("data.csv.part");
    fs::write(&output, "original").unwrap();
    fs::write(&part, "other job").unwrap();
    export(
        path,
        &["shop.db", "--query", "SELECT 1", "--output", "data.csv"],
        false,
    );
    for sql in [
        "CREATE TABLE x(i)",
        "SELECT 1; DELETE FROM x",
        "SELECT * FROM missing",
    ] {
        export(
            path,
            &["shop.db", "--query", sql, "--output", "data.csv", "--force"],
            false,
        );
        assert_eq!(fs::read_to_string(&output).unwrap(), "original");
    }
    export(
        path,
        &[
            "shop.db",
            "--force",
            "--query",
            "SELECT 1 AS n WHERE false",
            "--output",
            "data.csv",
        ],
        true,
    );
    assert_eq!(fs::read_to_string(output).unwrap().trim(), "n");
    assert_eq!(fs::read_to_string(part).unwrap(), "other job");
    assert_eq!(fs::metadata(path.join("shop.db")).unwrap().len(), 0);
    assert_eq!(fs::read_dir(path).unwrap().count(), 3);
}

#[test]
fn invalid_options_never_write_files_or_echo_secrets() {
    let dir = db();
    let path = dir.path();
    for args in [
        &["shop.db", "--output", "out.csv"][..],
        &[
            "shop.db", "--query", "SELECT 1", "--file", "x", "--output", "out.csv",
        ],
        &[
            "shop.db", "--query", "SELECT 1", "--output", "out.csv", "--force", "--force",
        ],
        &["shop.db", "--query", "SELECT 1", "--output", "out.xml"],
        &["shop.db", "--query", " ", "--output", "out.csv"],
        &["shop.db", "--file", "missing.sql", "--output", "out.csv"],
        &["missing.db", "--query", "SELECT 1", "--output", "out.csv"],
        &[
            "postgres://u:secret%40pass@host:bad/db",
            "--query",
            "SELECT 1",
            "--output",
            "out.csv",
        ],
        &[
            "libsql://db?authToken=secret&bad=yes",
            "--query",
            "SELECT 1",
            "--output",
            "out.csv",
        ],
        &["shop.db", "--secret", "--output", "out.csv"],
    ] {
        let output = export(path, args, false);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("secret"));
    }
    assert_eq!(fs::read_dir(path).unwrap().count(), 1);
}

#[test]
fn force_cannot_replace_the_database_or_sql_input() {
    let dir = db();
    let path = dir.path();
    fs::write(path.join("source.csv"), []).unwrap();
    fs::write(path.join("query.csv"), "SELECT 1").unwrap();
    for file in ["source.csv", "query.csv"] {
        export(
            path,
            &["source.csv", "--file", "query.csv", "--output", file, "--force"],
            false,
        );
    }
    assert_eq!(fs::read_to_string(path.join("query.csv")).unwrap(), "SELECT 1");
    assert_eq!(fs::metadata(path.join("source.csv")).unwrap().len(), 0);
}

#[tokio::test]
async fn duckdb_file_uses_the_duckdb_driver() {
    use castordb_core::engine::{self, Event, Request};
    use castordb_core::ConnectionConfig;
    let dir = tempfile::tempdir().unwrap();
    // Prepare a real DuckDB file before invoking the read-only CLI.
    let path = dir
        .path()
        .join("analytics.ddb")
        .display()
        .to_string()
        .replace('\'', "''");
    let (engine, mut events) = engine::spawn(100);
    engine
        .send(Request::Connect(ConnectionConfig::DuckDb {
            path: ":memory:".into(),
        }))
        .unwrap();
    assert!(matches!(events.recv().await, Some(Event::Connected { .. })));
    engine
        .send(Request::Execute {
            id: 1,
            sql: format!("ATTACH '{path}' AS sample; CREATE TABLE sample.n AS SELECT 42 AS i; DETACH sample"),
        })
        .unwrap();
    loop {
        match events.recv().await {
            Some(Event::Page { page, .. }) if page.done => break,
            Some(Event::Page { .. }) => {}
            other => panic!("Could not create DuckDB fixture: {other:?}"),
        }
    }
    export(
        dir.path(),
        &["analytics.ddb", "--query", "SELECT i FROM n", "--output", "n.csv"],
        true,
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("n.csv")).unwrap().trim(),
        "i\n42"
    );
}

#[test]
fn simultaneous_writers_cannot_clobber_the_winner() {
    use std::process::Stdio;
    let dir = db();
    let start = |sql: &str| {
        Command::new(env!("CARGO_BIN_EXE_castordb"))
            .current_dir(dir.path())
            .args(["export", "shop.db", "--query", sql, "--output", "winner.csv"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = start("SELECT 1 AS n");
    let second = start("SELECT 2 AS n");
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    assert_ne!(first.status.success(), second.status.success());
    let expected = if first.status.success() { "n\n1" } else { "n\n2" };
    assert_eq!(
        fs::read_to_string(dir.path().join("winner.csv")).unwrap().trim(),
        expected
    );
}
