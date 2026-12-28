use castordb_core::edits::{Change, EditPlan, Fields};
use castordb_core::{DatabaseDriver, DriverKind, QueryOptions, Row, TableInfo, TableKind, TableRef, Value};

/// The first two rows of `from` by id, in the driver's dialect.
fn first_two(kind: DriverKind, from: &str) -> String {
    match kind {
        DriverKind::SqlServer => format!("SELECT TOP 2 * FROM {from} ORDER BY id"),
        DriverKind::Oracle => format!("SELECT * FROM {from} ORDER BY id FETCH FIRST 2 ROWS ONLY"),
        _ => format!("SELECT * FROM {from} ORDER BY id LIMIT 2"),
    }
}

pub async fn exercise_read_only(
    driver: &dyn DatabaseDriver,
    schema: Option<String>,
) -> Result<(), castordb_core::DbError> {
    use castordb_core::DbError;
    assert!(driver.is_read_only());
    let table = TableRef {
        name: "people".into(),
        schema,
    };
    let columns = driver.list_columns(&table).await?;
    let name = table.sql_name_for(driver.kind());
    let mut cursor = driver.execute(
        format!(
            "/* test */ WITH t AS (SELECT * FROM {name}) {};",
            first_two(driver.kind(), "t")
        ),
        QueryOptions::new(1),
    );
    let first = cursor.next_page().await?.ok_or(DbError::NotConnected)?;
    assert_eq!(first.rows.len(), 1);
    assert_eq!(
        cursor.next_page().await?.ok_or(DbError::NotConnected)?.rows.len(),
        1
    );
    let plan = EditPlan::new(driver.kind(), &table, &columns, [Change::Delete(&first.rows[0])])?;
    assert!(matches!(driver.apply_edits(&plan).await, Err(DbError::ReadOnly)));
    let (_, rows) = tokio::sync::mpsc::channel(1);
    assert!(matches!(
        driver
            .import(None, &table, &["name".into()], rows, &Default::default())
            .await,
        Err(DbError::ReadOnly)
    ));
    for sql in [
        format!("DELETE FROM {name}"),
        format!("WITH ids AS (SELECT 1) DELETE FROM {name} WHERE id IN (SELECT * FROM ids)"),
        format!("SELECT 1; DELETE FROM {name}"),
        "PRAGMA query_only=OFF".into(),
        "SET TRANSACTION READ WRITE".into(),
    ] {
        let mut cursor = driver.execute(sql, QueryOptions::new(10));
        assert!(cursor.next_page().await.is_err());
    }
    let mut cursor = driver.execute(format!("SELECT COUNT(*) FROM {name}"), QueryOptions::new(10));
    assert_eq!(
        cursor.next_page().await?.ok_or(DbError::NotConnected)?.rows[0][0],
        Value::Int(super::ROWS)
    );
    Ok(())
}

async fn read(driver: &dyn DatabaseDriver, table: &TableRef) -> Vec<Row> {
    let sql = first_two(driver.kind(), &table.sql_name_for(driver.kind()));
    let mut cursor = driver.execute(sql, QueryOptions::new(10));
    cursor.next_page().await.unwrap().unwrap().rows
}

pub async fn exercise_edits(driver: &dyn DatabaseDriver, schema: Option<String>) {
    let table = TableRef {
        name: "people".into(),
        schema,
    };
    let columns = driver.list_columns(&table).await.unwrap();
    let rows = read(driver, &table).await;
    let tricky = Value::Text("O'Brien\\'); DELETE FROM people; --".into());
    let update = Fields::from([(1, tricky.clone()), (2, Value::Null)]);
    let insert = Fields::from([(0, Value::Text("2".into())), (1, Value::Text("".into()))]);
    let build = |changes| EditPlan::new(driver.kind(), &table, &columns, changes).unwrap();
    let batch = build(vec![
        Change::Update(&rows[0], &update),
        Change::Delete(&rows[1]),
        Change::Insert(&insert),
    ]);
    assert!(!format!("{batch:?}").contains("Brien"));
    driver.apply_edits(&batch).await.unwrap();
    let saved = read(driver, &table).await;
    assert_eq!(saved[0][1], tricky);
    assert_eq!(saved[0][2], Value::Null);
    let empty = match driver.kind() {
        // To Oracle an empty string is NULL.
        DriverKind::Oracle => Value::Null,
        _ => Value::Text(String::new()),
    };
    assert_eq!(saved[1][1], empty);

    // The second statement has a stale snapshot. Neither delete may persist.
    let stale = build(vec![Change::Delete(&saved[1]), Change::Delete(&rows[0])]);
    assert!(driver
        .apply_edits(&stale)
        .await
        .unwrap_err()
        .to_string()
        .contains("one affected row"));
    assert_eq!(read(driver, &table).await, saved);

    // Reusing key 2 violates the PK constraint after an otherwise valid delete.
    let duplicate = build(vec![Change::Delete(&saved[0]), Change::Insert(&insert)]);
    assert!(driver.apply_edits(&duplicate).await.is_err());
    assert_eq!(read(driver, &table).await, saved);
}

#[allow(dead_code)] // The MySQL and SQL Server tests do not use it.
/// Runs `sql` as written and after formatting it every way the editor can,
/// and checks that each version returns the same columns and rows.
pub async fn formatting_keeps_results(driver: &dyn DatabaseDriver, queries: &[&str]) {
    use castordb_core::format::{format, FormatOptions, KeywordCase};
    async fn run(driver: &dyn DatabaseDriver, sql: String) -> Vec<(Vec<String>, Vec<Row>)> {
        let mut cursor = driver.execute(sql.clone(), QueryOptions::new(1000));
        let mut pages = Vec::new();
        while let Some(page) = cursor
            .next_page()
            .await
            .unwrap_or_else(|error| panic!("{error}\n{sql}"))
        {
            let names = page.columns.iter().map(|column| column.name.clone()).collect();
            pages.push((names, page.rows));
        }
        pages
    }
    for sql in queries {
        let expected = run(driver, (*sql).to_owned()).await;
        assert!(!expected.is_empty(), "{sql}");
        for (indent, keywords) in [(2, KeywordCase::Upper), (4, KeywordCase::Lower)] {
            let formatted = format(sql, FormatOptions { indent, keywords });
            assert_ne!(&formatted, sql);
            assert_eq!(run(driver, formatted.clone()).await, expected, "\n{formatted}");
        }
    }
}

/// Exports `sql` to Excel and Parquet with its first row "loaded" and the
/// second pending in the cursor, as the UI does, and checks the values.
/// `sql` returns two rows of `id` (integer), `name` (Unicode text), `score`
/// (float), `missing` (NULL) and `formula` (text starting with `=`):
/// `1, 'Café ☕ 東京', 2.5, NULL, '=1+1'` and `2, 'second', -1.25, NULL, '@sum'`.
pub async fn export_keeps_types(driver: &dyn DatabaseDriver, sql: &str) {
    use std::sync::Arc;

    use castordb_core::export::{export, ExportFormat};

    let dir = tempfile::tempdir().expect("temp dir");
    for format in [ExportFormat::Xlsx, ExportFormat::Parquet] {
        let mut cursor = driver.execute(sql.into(), QueryOptions::new(1));
        let first = cursor.next_page().await.expect("first page").expect("page");
        let path = dir.path().join(format!("types.{}", format.extension()));
        let summary = export(
            path.clone(),
            format,
            first.columns,
            Arc::new(first.rows),
            Some(Arc::new(tokio::sync::Mutex::new(cursor))),
            Default::default(),
            |_| {},
        )
        .await
        .expect("export");
        assert_eq!(summary.rows_written, 2, "{format}");
        assert!(summary.cursor_drained);
        match format {
            ExportFormat::Xlsx => check_xlsx(&path),
            _ => check_parquet(&path),
        }
    }
}

fn check_xlsx(path: &std::path::Path) {
    let sheet = xlsx_part(path, "xl/worksheets/sheet1.xml");
    assert!(cell(&sheet, "A1").contains("<t>id</t>"), "{sheet}");
    assert!(cell(&sheet, "A2").contains("<v>1</v>"), "{sheet}");
    assert!(cell(&sheet, "B2").contains("Café ☕ 東京"), "{sheet}");
    assert!(cell(&sheet, "C3").contains("<v>-1.25</v>"), "{sheet}");
    assert!(
        !sheet.contains("r=\"D2\""),
        "NULL must stay an empty cell: {sheet}"
    );
    let formula = cell(&sheet, "E2");
    assert!(formula.contains("=1+1") && !formula.contains("<f>"), "{formula}");
    assert!(sheet.contains("<autoFilter ref=\"A1:E3\"/>"), "{sheet}");
    assert!(
        sheet.contains("ySplit=\"1\"") && sheet.contains("state=\"frozen\""),
        "{sheet}"
    );
    assert!(xlsx_part(path, "xl/styles.xml").contains("quotePrefix=\"1\""));
}

/// One file inside an .xlsx archive, as text.
pub fn xlsx_part(path: &std::path::Path, name: &str) -> String {
    use std::io::Read;

    let file = std::fs::File::open(path).expect("open xlsx");
    let mut archive = zip::ZipArchive::new(file).expect("xlsx is a zip archive");
    let mut text = String::new();
    archive
        .by_name(name)
        .expect("part in xlsx")
        .read_to_string(&mut text)
        .expect("read part");
    text
}

/// The XML of cell `reference` (e.g. `B2`) in a worksheet.
fn cell<'a>(sheet: &'a str, reference: &str) -> &'a str {
    let start = sheet
        .find(&format!("<c r=\"{reference}\""))
        .unwrap_or_else(|| panic!("no cell {reference} in {sheet}"));
    let end = sheet[start..].find("</c>").map_or(sheet.len(), |end| start + end);
    &sheet[start..end]
}

fn check_parquet(path: &std::path::Path) {
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Float64Type, Int64Type};
    use arrow_array::Array;

    let file = std::fs::File::open(path).expect("open parquet");
    let batches = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("parquet reader")
        .build()
        .expect("parquet reader")
        .collect::<Result<Vec<_>, _>>()
        .expect("read parquet");
    assert_eq!(batches.len(), 1, "two rows fit one batch");
    let batch = &batches[0];
    assert_eq!(batch.num_rows(), 2);
    let id = batch
        .column_by_name("id")
        .expect("id")
        .as_primitive::<Int64Type>();
    assert_eq!(id.values(), &[1, 2]);
    let name = batch.column_by_name("name").expect("name").as_string::<i32>();
    assert_eq!(name.value(0), "Café ☕ 東京");
    let score = batch
        .column_by_name("score")
        .expect("score")
        .as_primitive::<Float64Type>();
    assert_eq!(score.values(), &[2.5, -1.25]);
    assert_eq!(batch.column_by_name("missing").expect("missing").null_count(), 2);
    let formula = batch
        .column_by_name("formula")
        .expect("formula")
        .as_string::<i32>();
    assert_eq!(formula.value(1), "@sum");
}

/// Follows composite, self-referencing, repeated and NULL foreign keys from
/// `fk_shops` in `child` to `fk_areas` in `parent`. Both schemas must exist.
pub async fn exercise_references(
    driver: &dyn DatabaseDriver,
    child: Option<String>,
    parent: Option<String>,
) -> Result<(), castordb_core::DbError> {
    use castordb_core::browse::Browse;
    async fn run(driver: &dyn DatabaseDriver, sql: String) -> Result<Vec<Row>, castordb_core::DbError> {
        let mut cursor = driver.execute(sql, QueryOptions::new(100));
        let mut rows = Vec::new();
        while let Some(page) = cursor.next_page().await? {
            rows.extend(page.rows);
        }
        Ok(rows)
    }
    let table = |schema: &Option<String>, name: &str| TableRef {
        schema: schema.clone(),
        name: name.into(),
    };
    let (shops, areas) = (table(&child, "fk_shops"), table(&parent, "fk_areas"));
    let kind = driver.kind();
    let (s, a) = (shops.sql_name_for(kind), areas.sql_name_for(kind));
    for sql in [
        format!(
            "CREATE TABLE {a} (country VARCHAR(10) NOT NULL, code INT NOT NULL, PRIMARY KEY (country, code))"
        ),
        // Each key lists its columns in another order than the table does.
        format!(
            "CREATE TABLE {s} (id INT NOT NULL PRIMARY KEY, area INT, land VARCHAR(10), old_area INT,
             old_land VARCHAR(10), boss INT,
             FOREIGN KEY (land, area) REFERENCES {a} (country, code),
             FOREIGN KEY (old_land, old_area) REFERENCES {a} (country, code),
             FOREIGN KEY (boss) REFERENCES {s} (id))"
        ),
        format!("INSERT INTO {a} VALUES ('it''s', 1), ('it''s', 2), ('b', 1)"),
        format!("INSERT INTO {s} VALUES (1, 2, 'it''s', 1, 'b', NULL)"),
        format!("INSERT INTO {s} VALUES (2, NULL, 'it''s', NULL, NULL, 1)"),
    ] {
        run(driver, sql).await?;
    }
    let schema = driver.schema().await?;
    let known = driver.list_tables().await?;
    let rows = run(driver, format!("SELECT * FROM {s} ORDER BY id")).await?;
    let columns = ["id", "area", "land", "old_area", "old_land", "boss"];
    let follow = |row: usize, column: &str| {
        // Oracle turns names without quotes into uppercase.
        let column = match kind {
            DriverKind::Oracle => column.to_uppercase(),
            _ => column.to_owned(),
        };
        let found = schema.references(&shops, &column, |name| {
            let index = columns.iter().position(|c| c.eq_ignore_ascii_case(name))?;
            rows[row].get(index).cloned()
        });
        assert!(found.iter().all(|r| known.iter().any(|t| t.table == r.table)));
        assert!(found.len() < 2, "{found:?}");
        found.into_iter().next()
    };
    assert!(follow(0, "id").is_none());
    for column in ["area", "land"] {
        assert!(follow(1, column).is_some_and(|r| r.is_null()));
    }
    assert!(follow(0, "boss").is_some_and(|r| r.is_null()));
    let text = |s: &str| Value::Text(s.into());
    for (row, column, target, expected) in [
        (0, "area", &areas, vec![text("it's"), Value::Int(2)]),
        (0, "land", &areas, vec![text("it's"), Value::Int(2)]),
        (0, "old_area", &areas, vec![text("b"), Value::Int(1)]),
        (1, "boss", &shops, rows[0].clone()),
    ] {
        let reference = follow(row, column).expect("a foreign key");
        assert_eq!(&reference.table, target);
        let view = Browse {
            key: reference.key,
            ..Browse::default()
        };
        let sql = view.sql(target, kind, &[]).expect("a key filter");
        assert_eq!(run(driver, sql).await?, [expected]);
    }
    Ok(())
}

/// Runs a query with parameters of each type and checks that the values come
/// back intact, whatever they contain.
pub async fn parameters_keep_values(driver: &dyn DatabaseDriver) {
    use castordb_core::params::{bind, Param};
    let hostile = r#"O'Neil\'; DROP TABLE t; -- "☕" :id"#;
    let params = [
        ("text", Param::Text(hostile.into())),
        ("id", Param::Number("-7".into())),
        ("digits", Param::Text("42".into())),
        ("none", Param::Null),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    // Text converts to the type it is compared with, as in the grid's filters.
    let sql = "SELECT CASE WHEN x.id = :digits THEN 1 ELSE 0 END AS same, 1-:id AS n, :text AS body, \
               ':text' AS kept, CASE WHEN :none IS NULL THEN 1 ELSE 0 END AS missing -- :other\n\
               FROM (SELECT CAST(42 AS DECIMAL(9, 0)) AS id) x";
    let sql = bind(driver.kind(), sql, &params).unwrap();
    let mut cursor = driver.execute(sql.clone(), QueryOptions::new(10));
    let page = cursor
        .next_page()
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"))
        .unwrap();
    let row: Vec<_> = page.rows[0].iter().map(|value| value.to_text()).collect();
    assert_eq!(row, ["1", "8", hostile, ":text", "1"], "{sql}");
}

/// Reads the structure of a table with every kind of key, an index and
/// `trigger`, then runs its SQL on an empty place and expects the same again.
/// `{s}` in the arguments stands for the table's name.
pub async fn exercise_structure(
    driver: &dyn DatabaseDriver,
    schema: Option<String>,
    columns: &str,
    trigger: Option<(&str, &str)>,
) -> Result<castordb_core::structure::Structure, castordb_core::DbError> {
    let kind = driver.kind();
    let table = |name: &str| TableRef {
        schema: schema.clone(),
        name: name.into(),
    };
    let shops = table("st Shops");
    let (s, a, v) = (
        shops.sql_name_for(kind),
        table("st_areas").sql_name_for(kind),
        table("st_view").sql_name_for(kind),
    );
    let run = |sql: String| async move {
        let mut cursor = driver.execute(sql.clone(), QueryOptions::new(10));
        while cursor
            .next_page()
            .await
            .inspect_err(|_| eprintln!("{sql}"))?
            .is_some()
        {}
        Ok::<_, castordb_core::DbError>(())
    };
    // DuckDB has no cascading keys.
    let cascade = if kind == DriverKind::DuckDb {
        ""
    } else {
        "ON DELETE CASCADE"
    };
    run(format!(
        "CREATE TABLE {a} (country VARCHAR(10) NOT NULL, code INT NOT NULL, PRIMARY KEY (country, code))"
    ))
    .await?;
    run(format!(
        "CREATE TABLE {s} (id INT NOT NULL, name VARCHAR(20) DEFAULT 'it''s' NOT NULL, email VARCHAR(50), \
         area INT, land VARCHAR(10), price DECIMAL(9, 2), {columns} \
         CONSTRAINT st_pk PRIMARY KEY (id), CONSTRAINT st_email UNIQUE (email), \
         CONSTRAINT st_area FOREIGN KEY (land, area) REFERENCES {a} (country, code) {cascade}, \
         CONSTRAINT st_price CHECK (price > 0))"
    ))
    .await?;
    run(format!("CREATE UNIQUE INDEX st_name ON {s} (name, price)")).await?;
    if let Some((sql, _)) = trigger {
        run(sql.replace("{s}", &s)).await?;
    }
    run(format!("CREATE VIEW {v} AS SELECT id, name FROM {s}")).await?;

    let before = driver.structure(&shops).await?;
    let sql = &before.sql;
    let details: Vec<_> = before
        .keys
        .iter()
        .map(|key| {
            // Oracle turns names without quotes into uppercase.
            let mut detail = key.detail.replace('"', "");
            for name in ["email", "land", "area", "st_areas"] {
                detail = detail.replace(&name.to_uppercase(), name);
            }
            detail
        })
        .collect();
    assert_eq!(
        details.iter().filter(|d| d.starts_with("PRIMARY KEY")).count(),
        1,
        "{details:?}"
    );
    assert!(
        details
            .iter()
            .any(|d| d.contains("UNIQUE") && d.contains("(email)")),
        "{details:?}"
    );
    let link = details
        .iter()
        .find(|d| d.starts_with("FOREIGN KEY"))
        .expect("a foreign key");
    assert!(
        link.contains("(land, area)") && link.contains("st_areas"),
        "{link}"
    );
    assert_eq!(link.contains("ON DELETE CASCADE"), !cascade.is_empty(), "{link}");
    let unique = |item: &castordb_core::structure::Item| {
        item.name.eq_ignore_ascii_case("st_name")
            && item.detail.contains("UNIQUE")
            && item.detail.to_lowercase().contains("(name, price)")
    };
    // MySQL makes no difference between a unique key and a unique index.
    assert!(
        before.indexes.iter().chain(&before.keys).any(unique),
        "{before:?}"
    );
    // DuckDB does not keep the name of a check.
    assert!(sql.contains("CHECK"), "{sql}");
    match trigger {
        Some((_, event)) => {
            assert_eq!(before.triggers.len(), 1);
            assert_eq!(before.triggers[0].detail, event);
        }
        None => assert!(before.triggers.is_empty()),
    }

    let view = driver.structure(&table("st_view")).await?;
    assert!(
        !view.rebuilt && view.sql.to_uppercase().contains("VIEW"),
        "{view:?}"
    );
    assert!(view.keys.is_empty() && view.indexes.is_empty(), "{view:?}");

    run(format!("DROP VIEW {v}")).await?;
    run(format!("DROP TABLE {s}")).await?;
    let gone = driver.structure(&shops).await;
    assert!(gone.is_err(), "{gone:?}");
    let statements: Vec<String> = match kind {
        DriverKind::SqlServer => sql.split("\nGO\n").map(str::to_owned).collect(),
        DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb | DriverKind::Oracle => {
            vec![sql.clone()]
        }
        DriverKind::MySql | DriverKind::Postgres | DriverKind::ClickHouse => {
            castordb_core::sql::split_statements(sql)
                .into_iter()
                .map(|range| sql[range].to_owned())
                .collect()
        }
    };
    for statement in statements {
        run(statement).await?;
    }
    assert_eq!(driver.structure(&shops).await?, before);
    Ok(before)
}

/// Runs `setup`, which creates `source` with rows and an empty `copy` with the
/// same columns, exports `source` as `INSERT` statements for `copy` with its
/// first row "loaded", runs them and expects both tables to be equal.
pub async fn inserts_rebuild_a_table(driver: &dyn DatabaseDriver, setup: &str, copy: TableRef) {
    use std::sync::Arc;

    use castordb_core::{export::export, export::Output, InsertInto};

    async fn run(driver: &dyn DatabaseDriver, sql: String) -> Vec<Row> {
        let mut cursor = driver.execute(sql.clone(), QueryOptions::new(100));
        let mut rows = Vec::new();
        while let Some(page) = cursor
            .next_page()
            .await
            .unwrap_or_else(|error| panic!("{error}\n{sql}"))
        {
            rows.extend(page.rows);
        }
        rows
    }
    let kind = driver.kind();
    run(driver, setup.to_owned()).await;
    let source = TableRef {
        name: "source".into(),
        ..copy.clone()
    };
    let select = |table: &TableRef| format!("SELECT * FROM {} ORDER BY id", table.sql_name_for(kind));

    let mut cursor = driver.execute(select(&source), QueryOptions::new(1));
    let first = cursor.next_page().await.expect("first page").expect("page");
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("copy.sql");
    export(
        path.clone(),
        Output::Insert(InsertInto {
            kind,
            table: copy.clone(),
        }),
        first.columns,
        Arc::new(first.rows),
        Some(Arc::new(tokio::sync::Mutex::new(cursor))),
        Default::default(),
        |_| {},
    )
    .await
    .expect("export");
    let script = std::fs::read_to_string(path).expect("read export");
    run(driver, script.clone()).await;
    let expected = run(driver, select(&source)).await;
    assert!(expected.len() > 1);
    assert_eq!(run(driver, select(&copy)).await, expected, "\n{script}");
}

/// Starts `slow`, which must run for long and contain `castor_slow`, finds it
/// in the list of active queries and stops it.
#[allow(dead_code)] // SQLite and DuckDB have no server to ask.
pub async fn a_running_query_is_listed_and_stopped(driver: &dyn DatabaseDriver, slow: &str) {
    use castordb_core::{activity, activity::Running, DbError};
    use std::time::{Duration, Instant};

    async fn find(driver: &dyn DatabaseDriver) -> Option<Running> {
        let running = driver.running_queries().await.expect("list");
        running
            .into_iter()
            .find(|query| query.sql.contains("castor_slow"))
    }
    let mut cursor = driver.execute(slow.into(), QueryOptions::new(10));
    let started = Instant::now();
    let query = loop {
        if let Some(query) = find(driver).await {
            break query;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "never listed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!query.id.is_empty() && !query.user.is_empty(), "{query:?}");
    assert!((0.0..10.0).contains(&query.seconds), "{query:?}");

    // The same id, but the query seen before had been running for longer.
    let older = Running {
        seconds: query.seconds + 60.0,
        ..query.clone()
    };
    assert!(matches!(
        activity::stop(driver, &older).await,
        Err(DbError::Finished)
    ));
    assert!(find(driver).await.is_some());

    activity::stop(driver, &query).await.expect("stop");
    let result = tokio::time::timeout(Duration::from_secs(5), cursor.next_page()).await;
    assert!(result.expect("stopped in time").is_err());
    assert!(matches!(
        activity::stop(driver, &query).await,
        Err(DbError::Finished)
    ));
}

/// Compares the rows of `castor_diff`, which `setup` creates on the server,
/// with a DuckDB table that holds the same values except for four rows.
/// `types` are the server's types for a boolean, a decimal, a timestamp, a
/// date, a UUID and a double.
#[allow(dead_code)] // SQLite and DuckDB compare their own files.
pub async fn rows_match_another_engine(
    config: castordb_core::ConnectionConfig,
    schema: Option<&str>,
    types: [&str; 6],
    suffix: &str,
) {
    use castordb_core::engine::{self, EngineHandle, Event, Request};
    use castordb_core::{diff, ConnectionConfig};
    use std::sync::atomic::AtomicU64;

    async fn side(config: ConnectionConfig, table: TableRef, setup: String) -> diff::Side {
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
        async fn run(engine: &EngineHandle, sql: String) {
            let (pages, mut rows) = tokio::sync::mpsc::channel(1);
            let request = Request::Stream {
                sql: sql.clone(),
                pages,
            };
            engine.send(request).expect("engine");
            while let Some(page) = rows.recv().await {
                page.unwrap_or_else(|error| panic!("{error}\n{sql}"));
            }
        }
        for statement in setup.split(";;") {
            run(&engine, statement.into()).await;
        }
        engine.send(Request::LoadColumns(table.clone())).expect("engine");
        let columns = loop {
            if let Event::Columns { columns, .. } = events.recv().await.expect("event") {
                break columns;
            }
        };
        diff::Side {
            engine,
            kind,
            table,
            columns,
        }
    }
    let setup = |name: &str, types: [&str; 6], suffix: &str, rows: &str| {
        let [flag, price, at, day, who, score] = types;
        format!(
            "DROP TABLE IF EXISTS {name};;
             CREATE TABLE {name} (id INT NOT NULL PRIMARY KEY, name VARCHAR(40) NULL, flag {flag}, price {price}, \
               happened {at}, day {day}, who {who}, score {score}) {suffix};;
             INSERT INTO {name} VALUES {rows}"
        )
    };
    let row = |id: u32, name: &str, price: &str| {
        format!(
            "({id}, '{name}', '{}', {price}, '2026-01-02 03:04:05.250', '2026-01-02', \
             '0a000000-0000-0000-0000-00000000000b', 0.1)",
            id % 2
        )
    };
    let nulls = "(6, NULL, NULL, NULL, NULL, NULL, NULL, NULL)".to_owned();
    // Not empty text, which Oracle turns into NULL.
    let common = [row(1, "O''Neil", "1.50"), row(2, " ", "-7"), nulls];
    let rows = |extra: [String; 3]| [common.as_slice(), &extra].concat().join(", ");

    let table = TableRef {
        schema: schema.map(Into::into),
        name: "castor_diff".into(),
    };
    let name = table.sql_name_for(config.kind());
    let theirs = [row(3, "old", "2"), row(4, "same", "3"), row(5, "gone", "1")];
    let ours = [row(3, "new", "2"), row(4, "same", "3.01"), row(7, "added", "1")];
    let sides = [
        side(config, table, setup(&name, types, suffix, &rows(theirs))).await,
        side(
            ConnectionConfig::DuckDb {
                path: ":memory:".into(),
            },
            TableRef {
                schema: None,
                name: "castor_diff".into(),
            },
            setup(
                "castor_diff",
                ["BOOLEAN", "DECIMAL(18, 6)", "TIMESTAMP", "DATE", "UUID", "DOUBLE"],
                "",
                &rows(ours),
            ),
        )
        .await,
    ];
    let report = diff::compare(&sides, &[0], &AtomicU64::new(0))
        .await
        .expect("compare");
    assert_eq!(
        (report.equal, report.changed, report.only),
        (3, 2, [1, 1]),
        "{report:#?}"
    );
    let mut changed: Vec<_> = report.differences.iter().map(|d| d.changed.clone()).collect();
    changed.sort();
    assert_eq!(changed, [vec![], vec![], vec![1], vec![3]], "{report:#?}");

    // The same tables have most types, so look for values in them too.
    for side in &sides {
        for (text, expected) in [
            ("o'nEIL", vec![(1, 1)]),
            ("a000000-0000", vec![(6, 5)]),
            ("%", vec![]),
        ] {
            let found = castordb_core::search::count(
                side.engine.clone(),
                side.kind,
                side.table.clone(),
                side.columns.clone(),
                text.into(),
            )
            .await
            .expect("search");
            assert_eq!(found, expected, "{:?} {text}", side.kind);
        }
    }
}

/// Runs `setup`, backs up its tables and views (those in `schemas`, or all),
/// runs `drop` and then the backup, and expects the same rows and structure.
/// Then `next` must work, which adds rows with the numbers that follow.
pub async fn a_backup_can_be_run_again(
    driver: &dyn DatabaseDriver,
    schemas: &[&str],
    [setup, drop, next]: [&str; 3],
) -> String {
    use castordb_core::{backup, TableInfo};

    async fn run(driver: &dyn DatabaseDriver, sql: &str) -> Vec<Row> {
        let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(100));
        let mut rows = Vec::new();
        while let Some(page) = cursor
            .next_page()
            .await
            .unwrap_or_else(|error| panic!("{error}\n{sql}"))
        {
            rows.extend(page.rows);
        }
        rows
    }
    type Snapshot = Vec<(TableInfo, Vec<Row>, String)>;
    async fn snapshot(driver: &dyn DatabaseDriver, schemas: &[&str]) -> Snapshot {
        let mut found = Vec::new();
        for info in driver.list_tables().await.expect("tables") {
            let schema = info.table.schema.as_deref().unwrap_or_default();
            if schemas.is_empty() || schemas.contains(&schema) {
                let name = info.table.sql_name_for(driver.kind());
                let mut rows = run(driver, &format!("SELECT * FROM {name}")).await;
                rows.sort_by_cached_key(|row| format!("{row:?}"));
                let structure = driver.structure(&info.table).await.expect("structure");
                // Oracle remembers that its restored counter went on from there.
                let sql = structure.sql.replace("START WITH 1101", "START WITH 1");
                found.push((info, rows, sql));
            }
        }
        found
    }
    run(driver, setup).await;
    let before = snapshot(driver, schemas).await;
    assert!(before.len() > 2);
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("backup.sql");
    let tables: Vec<_> = before.iter().map(|(info, ..)| info.clone()).collect();
    let rows = backup::write(driver, path.clone(), tables.clone(), Default::default(), |_| {})
        .await
        .expect("backup");
    assert!(rows > 0);
    let script = std::fs::read_to_string(&path).expect("read backup");

    let cancelled = tokio_util::sync::CancellationToken::new();
    cancelled.cancel();
    let result = backup::write(driver, path.clone(), tables, cancelled, |_| {}).await;
    assert!(result.is_err_and(|error| error.is_cancelled()));
    assert_eq!(std::fs::read_to_string(&path).expect("still there"), script);
    assert_eq!(std::fs::read_dir(dir.path()).expect("folder").count(), 1);

    run(driver, drop).await;
    assert_eq!(snapshot(driver, schemas).await, []);
    run(driver, &script).await;
    let after = snapshot(driver, schemas).await;
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(before, after, "\n{script}");
    }
    assert_eq!(before.len(), after.len());
    run(driver, next).await;
    script
}

/// A script that fails after its own `BEGIN` must not leave the transaction
/// open in a connection that other queries use later. `table` has rows.
#[allow(dead_code)] // Oracle has no `BEGIN`.
pub async fn a_failed_script_leaves_no_transaction(driver: &dyn DatabaseDriver, begin: &str, table: &str) {
    let run = async |sql: String| {
        let mut cursor = driver.execute(sql, QueryOptions::new(10));
        let mut rows = Vec::new();
        while let Some(page) = cursor.next_page().await? {
            rows.extend(page.rows);
        }
        Ok::<_, castordb_core::DbError>(rows)
    };
    let count = format!("SELECT count(*) FROM {table}");
    let before = run(count.clone()).await.expect("count");
    for _ in 0..3 {
        let sql = format!("{begin}; DELETE FROM {table}; SELECT nothing FROM nowhere; COMMIT;");
        assert!(run(sql).await.is_err());
    }
    // Enough to reach every connection of the pool.
    for _ in 0..12 {
        assert_eq!(run(count.clone()).await.expect("count again"), before);
    }
    run(format!("DELETE FROM {table} WHERE 1 = 0"))
        .await
        .expect("not locked");
}

async fn rows_of(driver: &dyn DatabaseDriver, sql: &str) -> Result<Vec<Row>, castordb_core::DbError> {
    let mut cursor = driver.execute(sql.into(), QueryOptions::new(100));
    let mut rows = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        rows.extend(page.rows);
    }
    Ok(rows)
}

/// Creates a table with [`castordb_core::design`], changes everything that the
/// engine can change, and checks that the rows stay. `types` are those of a
/// text, a number and a longer text. Drop `design a` and `design c` first.
pub async fn a_design_creates_and_changes_a_table(
    driver: &dyn DatabaseDriver,
    schema: Option<String>,
    types: [&str; 3],
) -> Vec<String> {
    use castordb_core::design::{Column, Design, Index};
    let kind = driver.kind();
    let run = async |design: &Design| {
        let sql = design.script().expect("a complete design");
        rows_of(driver, &sql)
            .await
            .unwrap_or_else(|error| panic!("{error}\n{sql}"));
        sql
    };
    let column = |name: &str, data_type: &str| Column {
        name: name.into(),
        data_type: data_type.into(),
        nullable: true,
        ..Column::default()
    };
    let table = |name: &str| TableRef {
        schema: schema.clone(),
        name: name.into(),
    };
    let load = async |name: &str| {
        let table = table(name);
        let columns = driver.list_columns(&table).await.expect("columns");
        let structure = driver.structure(&table).await.expect("structure");
        (
            Design::modify(kind, table, &columns, &structure),
            columns,
            structure,
        )
    };
    let q = |name: &str| kind.quote(name);
    let mut sql = Vec::new();

    let mut parent = Design::create(kind, schema.clone());
    parent.name = "design a".into();
    sql.push(run(&parent).await);

    // A table without a key gets one later.
    let mut plain = Design::create(kind, schema.clone());
    plain.name = "design d".into();
    plain.columns = vec![column("code", types[1])];
    sql.push(run(&plain).await);
    let (mut plain, ..) = load("design d").await;
    if plain.can_set_primary_key() {
        plain.columns[0].primary_key = true;
        sql.push(run(&plain).await);
        let (_, columns, structure) = load("design d").await;
        assert!(
            columns[0].primary_key && !columns[0].nullable,
            "{}",
            structure.sql
        );
    }

    let mut child = Design::create(kind, schema.clone());
    child.name = "design b".into();
    child.columns.push(Column {
        default: "'it''s'".into(),
        nullable: false,
        ..column("na me", types[0])
    });
    child.columns.push(column("amount", types[1]));
    let mut parent_id = column("parent", types[1]);
    parent_id.references = Some((table("design a"), "id".into()));
    child.columns.push(parent_id);
    // DuckDB drops no column before one that has a key.
    child.columns.push(column("gone", types[0]));
    if child.can_index() {
        child.new_indexes.push(Index {
            name: "design_i".into(),
            unique: true,
            columns: vec![1, 2],
        });
    }
    sql.push(run(&child).await);
    let name = table("design b").sql_name_for(kind);
    // The other engines number the rows.
    let (id, one) = match kind {
        DriverKind::DuckDb => (q("id") + ", ", "1, "),
        _ => (String::new(), ""),
    };
    let insert = format!(
        "INSERT INTO {name} ({id}{}, {}) VALUES ({one}'x', 5)",
        q("na me"),
        q("amount")
    );
    rows_of(driver, &insert).await.expect("insert");

    // What was read back needs no change.
    let (mut design, columns, structure) = load("design b").await;
    assert_eq!(design.statements(), Ok(Vec::new()), "{}", structure.sql);
    assert_eq!(columns.len(), 5);
    assert!(columns[0].primary_key && !columns[0].nullable, "{columns:?}");
    if child.can_reference(&child.columns[3]) {
        assert!(structure.sql.contains("design a"), "{}", structure.sql);
    }
    if child.can_index() {
        assert_eq!(structure.indexes.len(), 1);
    }

    // A script that fails half way changes nothing, where the engine has transactions for it.
    if !matches!(kind, DriverKind::ClickHouse | DriverKind::Oracle) {
        let mut wrong = design.clone();
        wrong.columns[2].name = "renamed".into();
        wrong.columns.push(column("bad", "no such type at all ("));
        let wrong = wrong.script().expect("a design");
        assert!(rows_of(driver, &wrong).await.is_err());
        assert_eq!(load("design b").await.1, columns, "{wrong}");
    }

    for index in &mut design.indexes {
        index.dropped = true;
    }
    if design.can_drop_keys() {
        for key in &mut design.keys {
            key.dropped = key.item.detail.starts_with("FOREIGN");
        }
    }
    design.name = "design c".into();
    design.columns[1].name = "new name".into();
    if design.can_change(&design.columns[1]) {
        design.columns[1].data_type = types[2].into();
        design.columns[2].nullable = kind == DriverKind::ClickHouse;
    }
    design.columns[4].dropped = true;
    assert_eq!(design.lost(), ["gone"]);
    let mut other = column("other", types[1]);
    if design.can_reference(&other) {
        other.references = Some((table("design a"), "id".into()));
    }
    design.columns.push(other);
    let mut filled = column("filled", types[0]);
    filled.default = "'full'".into();
    filled.nullable = design.kind().is_sqlite();
    design.columns.push(filled);
    if design.can_index() {
        design.new_indexes.push(Index {
            name: "design_j".into(),
            unique: false,
            columns: vec![6, 1],
        });
    }
    sql.push(run(&design).await);

    let (after, columns, structure) = load("design c").await;
    let names: Vec<_> = columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(names, ["id", "new name", "amount", "parent", "other", "filled"]);
    assert_eq!(after.statements(), Ok(Vec::new()), "{}", structure.sql);
    if design.can_change(&design.columns[1]) {
        assert_eq!(
            columns[2].nullable, design.columns[2].nullable,
            "{}",
            structure.sql
        );
        let data_type = after.columns[1].data_type.to_lowercase();
        assert!(data_type.contains(&types[2].to_lowercase()), "{data_type}");
    }
    if design.can_drop_keys() {
        let links = structure
            .keys
            .iter()
            .filter(|key| key.detail.starts_with("FOREIGN"));
        assert_eq!(links.count(), 1, "{}", structure.sql);
    }
    if design.can_index() {
        let indexes = structure.indexes.iter().map(|index| index.name.to_lowercase());
        // MySQL keeps the index of the foreign key.
        let indexes: Vec<_> = indexes.filter(|name| name.starts_with("design")).collect();
        assert_eq!(indexes, ["design_j"]);
    }
    let name = table("design c").sql_name_for(kind);
    let rows = rows_of(
        driver,
        &format!(
            "SELECT {}, {}, {} FROM {name}",
            q("new name"),
            q("amount"),
            q("filled")
        ),
    )
    .await
    .expect("rows");
    let text = |value: &Value| value.to_text().to_string();
    // Its text became bytes there, for lack of another kind of text.
    let first = if kind == DriverKind::DuckDb { "0x78" } else { "x" };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].iter().map(text).collect::<Vec<_>>(), [first, "5", "full"]);
    tables_are_emptied_and_dropped(driver, schema).await;
    sql
}

/// A table that another one points to stays as it is, with the engine's own error.
async fn tables_are_emptied_and_dropped(driver: &dyn DatabaseDriver, schema: Option<String>) {
    use castordb_core::design::Removal::{Drop, Empty};
    let kind = driver.kind();
    let object = |name: &str, kind| TableInfo {
        table: TableRef {
            schema: schema.clone(),
            name: name.into(),
        },
        kind,
    };
    let parent = object("remove a", TableKind::Table);
    let child = object("remove b", TableKind::Table);
    let view = object("remove v", TableKind::View);
    let [a, b, v] = [&parent, &child, &view].map(|object| object.table.sql_name_for(kind));
    let run = async |sql: String| {
        let result = rows_of(driver, &sql).await;
        result.map_err(|error| format!("{error}\n{sql}"))
    };
    let rows = async |table: &str| {
        let rows = run(format!("SELECT * FROM {table}")).await;
        rows.expect("rows").len()
    };
    let linked = kind != DriverKind::ClickHouse;
    let (key, link) = match kind {
        DriverKind::ClickHouse => (") ENGINE = MergeTree ORDER BY id", String::new()),
        _ => (
            ", PRIMARY KEY (id))",
            format!(", FOREIGN KEY (id) REFERENCES {a} (id)"),
        ),
    };
    for sql in [
        format!("CREATE TABLE {a} (id INT NOT NULL{key}"),
        format!("CREATE TABLE {b} (id INT NOT NULL{link}{key}"),
        format!("INSERT INTO {a} (id) VALUES (1)"),
        format!("INSERT INTO {b} (id) VALUES (1)"),
        format!("CREATE VIEW {v} AS SELECT id FROM {b}"),
    ] {
        run(sql).await.expect("setup");
    }
    run(Drop.sql(kind, &view)).await.expect("drop the view");
    if linked {
        for removal in [Empty, Drop] {
            let sql = removal.sql(kind, &parent);
            assert!(run(sql.clone()).await.is_err(), "{sql}");
            assert_eq!((rows(&a).await, rows(&b).await), (1, 1), "{sql}");
        }
    }
    for object in [&child, &parent] {
        let name = object.table.sql_name_for(kind);
        run(Empty.sql(kind, object)).await.expect("empty");
        assert_eq!(rows(&name).await, 0);
        run(Drop.sql(kind, object)).await.expect("drop");
    }
    let left = driver.list_tables().await.expect("tables");
    let left = left
        .iter()
        .find(|object| object.table.name.starts_with("remove "));
    assert_eq!(left, None);
}

/// Every query of a script has its own result, and only the last one waits to be
/// asked for more rows. `people` has ids from 1; `change` is a statement
/// without a result. Pages have 10 rows.
pub async fn a_script_returns_every_result(driver: &dyn DatabaseDriver, people: &str, change: &str) {
    let ids = |test: &str| format!("SELECT id FROM {people} WHERE id {test}");
    let sql = [
        ids("BETWEEN 5 AND 17"),
        change.to_owned(),
        ids("< 0"),
        ids("BETWEEN 5 AND 29"),
    ]
    .join(";\n");
    let mut cursor = driver.execute(sql, QueryOptions::new(10));
    let (mut rows, mut names) = ([0; 3], [0; 3]);
    let mut last = Vec::new();
    while let Some(page) = cursor.next_page().await.expect("script") {
        rows[page.result] += page.rows.len();
        names[page.result] = names[page.result].max(page.columns.len());
        assert!(!page.cut);
        if page.result == 2 {
            last.push((page.rows.len(), page.complete, page.done));
        } else {
            assert!(page.complete && !page.done);
        }
    }
    assert_eq!((rows, names), ([13, 0, 25], [1; 3]));
    assert_eq!(last, [(10, false, false), (10, false, false), (5, true, true)]);
}
