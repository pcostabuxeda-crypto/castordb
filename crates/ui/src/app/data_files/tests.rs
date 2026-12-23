use super::*;
#[test]
fn quote_local_paths() {
    assert_eq!(
        relation(Path::new("O'Brien.CSV")).unwrap(),
        "read_csv_auto('O''Brien.CSV')"
    );
    for path in [
        "*.csv",
        "one?.pq",
        "a[2].parquet",
        "https://example.com/data.json",
        "shop.db",
    ] {
        assert!(relation(Path::new(path)).is_err());
    }
}

use crate::app::engine;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn next(app: &mut App, events: &mut UnboundedReceiver<Event>) -> TestResult {
    let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await?
        .ok_or("Engine stopped")?;
    let _ = app.update(Message::Engine(event));
    Ok(())
}

async fn finish(app: &mut App, events: &mut UnboundedReceiver<Event>) -> TestResult {
    while app.files.pending.is_some() {
        next(app, events).await?;
    }
    if let Some(error) = &app.files.error {
        return Err(error.clone().into());
    }
    Ok(())
}

async fn workspace() -> TestResult<(App, UnboundedReceiver<Event>)> {
    let (mut app, _) = App::with_startup(None);
    let (engine, mut events) = engine::spawn(2);
    let _ = app.update(Message::EngineReady(engine));
    let _ = app.update(Message::DuckDbMemory);
    next(&mut app, &mut events).await?;
    let _ = app.update(message(Action::Open));
    assert!(app.files.open);
    Ok((app, events))
}

#[tokio::test]
async fn preview_stats_and_generated_query_are_independent_of_editor() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("O'Brien.csv");
    let mut csv = String::from("id,\"item\"\"name\",price\n");
    for i in 1..=60 {
        csv.push_str(&format!("{i},widget,{}\n", if i % 2 == 0 { "9.5" } else { "" }));
    }
    std::fs::write(&path, csv)?;
    let (mut app, mut events) = workspace().await?;
    app.tab_mut().editor = text_editor::Content::with_text("SELECT 123;");
    let _ = app.update(Message::FileDropped(path.clone()));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.sample.len(), SAMPLE);
    assert_eq!(app.files.sample[0][2], None);
    assert_eq!(app.files.fields.len(), 3);
    assert_eq!(app.files.total, None);
    let _ = app.update(message(Action::Analyze));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.total, Some(60));
    let id = app.files.fields[0].stats.as_ref().unwrap();
    assert_eq!((&*id.min, &*id.max), ("1", "60"));
    assert!(app.files.fields[2]
        .stats
        .as_ref()
        .unwrap()
        .nulls
        .starts_with("50"));
    let _ = app.update(message(Action::All(false)));
    assert!(app.files.query().is_none());
    let _ = app.update(message(Action::Toggle(1, true)));
    let _ = app.update(message(Action::Query));
    assert!(!app.files.open);
    assert_eq!(app.tabs[0].editor.text(), "SELECT 123;");
    let sql = app.tab().editor.text();
    assert!(
        sql.starts_with("SELECT \"item\"\"name\"\nFROM read_csv_auto("),
        "{sql}"
    );
    assert!(sql.contains("O''Brien.csv"));
    assert!(app.tab().dirty && app.tab().query.is_none() && app.tab().file.is_none());
    assert!(app.history.entries.is_empty());
    let _ = app.update(Message::Run(crate::editor::RunScope::All));
    next(&mut app, &mut events).await?;
    assert_eq!(app.tab().grid.rows()[0], vec![Value::Text("widget".into())]);
    Ok(())
}

#[tokio::test]
async fn switching_files_cancels_stale_previews_and_close_ignores_late_results() -> TestResult {
    let dir = tempfile::tempdir()?;
    let json = dir.path().join("data.ndjson");
    let csv = dir.path().join("data.csv");
    std::fs::write(&json, "{\"key\":7}\n")?;
    std::fs::write(&csv, "id\n88\n")?;
    let (mut app, mut events) = workspace().await?;
    let _ = app.update(message(Action::Add(vec![csv.clone(), json, csv])));
    let old = app.files.pending.unwrap().0;
    let _ = app.update(message(Action::Select(1)));
    let _ = app.update(Message::Engine(Event::QueryFailed {
        id: old,
        error: "late error".into(),
    }));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.paths.len(), 2);
    assert_eq!(app.files.fields[0].name, "key");
    assert_eq!(app.files.sample[0][0].as_deref(), Some("7"));
    let _ = app.update(message(Action::Remove(0)));
    assert_eq!(app.files.active, 0);
    let _ = app.update(message(Action::Analyze));
    let _ = app.update(Message::Cancel);
    assert!(app.files.pending.is_none() && !app.files.open);
    let _ = app.update(message(Action::Add(vec!["late.csv".into()])));
    assert_eq!(app.files.paths.len(), 1);
    let _ = app.update(Message::Engine(Event::Disconnected));
    assert!(app.files.paths.is_empty());
    Ok(())
}

#[test]
fn explorer_requires_writable_duckdb() {
    let (mut app, _) = App::with_startup(None);
    for (kind, read_only) in [(DriverKind::Sqlite, false), (DriverKind::DuckDb, true)] {
        app.connection = ConnectionState::Connected {
            kind,
            label: "test".into(),
        };
        app.safety.read_only = read_only;
        let _ = app.update(message(Action::Open));
        assert!(!app.files.open);
    }
}

#[tokio::test]
async fn parquet_analysis_can_retry_after_a_missing_file_and_cancel() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sales.parquet");
    let (mut app, mut events) = workspace().await?;
    let _ = app.update(message(Action::Add(vec![path.clone()])));
    assert!(finish(&mut app, &mut events).await.is_err());
    assert!(app.files.query().is_none());
    let id = app.next_query_id;
    app.next_query_id += 1;
    let sql = format!(
        "COPY (SELECT i, 3*i AS amount FROM range(100) t(i)) TO '{}' (FORMAT PARQUET)",
        path.display().to_string().replace('\'', "''")
    );
    assert!(app.send(Request::Execute { id, sql }));
    next(&mut app, &mut events).await?;
    let _ = app.update(message(Action::Preview));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.sample.len(), SAMPLE);
    assert!(app.files.query().unwrap().contains("read_parquet("));
    let _ = app.update(message(Action::Analyze));
    let _ = app.update(message(Action::Stop));
    assert!(app.files.pending.is_none() && app.files.total.is_none());
    assert_eq!(app.files.fields.len(), 2);
    let _ = app.update(message(Action::Analyze));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.total, Some(100));
    assert_eq!(app.files.fields[1].stats.as_ref().unwrap().max, "297");
    Ok(())
}

fn names(app: &App) -> Vec<&str> {
    app.files.fields.iter().map(|f| f.name.as_str()).collect()
}

/// Adds the files, ticks them all and combines them.
async fn combine(app: &mut App, events: &mut UnboundedReceiver<Event>, paths: Vec<PathBuf>) -> TestResult {
    let _ = app.update(message(Action::Add(paths)));
    finish(app, events).await?;
    let _ = app.update(message(Action::MarkAll(true)));
    let _ = app.update(message(Action::Combine));
    finish(app, events).await
}

#[tokio::test]
async fn combined_csv_files_line_up_by_name_and_keep_their_source() -> TestResult {
    let dir = tempfile::tempdir()?;
    let north = dir.path().join("O'Brien north.csv");
    let south = dir.path().join("south.csv");
    // The first file alone would fill a plain LIMIT preview.
    let mut rows = String::from("id,name,qty\n");
    for i in 1..=60 {
        rows.push_str(&format!("{i},lamp,{i}\n"));
    }
    std::fs::write(&north, rows)?;
    std::fs::write(&south, "QTY;ID;extra\nmany;900;2026-01-02\n")?;
    let (mut app, mut events) = workspace().await?;
    combine(&mut app, &mut events, vec![north.clone(), south.clone()]).await?;
    assert_eq!(names(&app), ["id", "name", "qty", "extra"]);
    let last = app.files.sample.last().ok_or("No rows")?;
    let last: Vec<_> = last.iter().map(Option::as_deref).collect();
    assert_eq!(last, [Some("900"), None, Some("many"), Some("2026-01-02")]);
    assert_eq!(
        app.files.differences,
        [
            "name: not in south.csv. Those rows show NULL.",
            "qty: BIGINT in O'Brien north.csv; VARCHAR in south.csv. Read as VARCHAR.",
            "extra: not in O'Brien north.csv. Those rows show NULL.",
        ]
    );
    let sql = app.files.query().ok_or("No SQL")?;
    assert!(sql.starts_with("SELECT *\nFROM read_csv_auto([\n"), "{sql}");
    assert!(sql.contains("O''Brien north.csv") && sql.contains("union_by_name = true)"));

    // The source file column keeps the columns that were left out.
    let _ = app.update(message(Action::Toggle(1, false)));
    let _ = app.update(message(Action::Origin(true)));
    finish(&mut app, &mut events).await?;
    assert_eq!(names(&app), ["source_file", "id", "name", "qty", "extra"]);
    assert!(!app.files.fields[2].selected);
    assert_eq!(app.files.sample[0][0].as_deref(), Some("O'Brien north.csv"));
    let _ = app.update(message(Action::Analyze));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.total, Some(61));
    let source = app.files.fields[0].stats.as_ref().ok_or("No statistics")?;
    assert_eq!(source.max, "south.csv");

    let _ = app.update(message(Action::Query));
    assert!(!app.files.open && app.tab().dirty && app.tab().query.is_none());
    let sql = app.tab().editor.text().replace("LIMIT 1000", "ORDER BY id DESC");
    app.tab_mut().editor = text_editor::Content::with_text(&sql);
    let _ = app.update(Message::Run(crate::editor::RunScope::All));
    next(&mut app, &mut events).await?;
    assert_eq!(
        app.tab().grid.rows().first(),
        Some(&vec![
            Value::Text("south.csv".into()),
            Value::Int(900),
            Value::Text("many".into()),
            Value::Text("2026-01-02".into()),
        ]),
        "{sql}"
    );
    Ok(())
}

#[tokio::test]
async fn source_column_avoids_existing_names_and_repeated_file_names() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut paths = Vec::new();
    for year in ["2025", "2026"] {
        std::fs::create_dir(dir.path().join(year))?;
        let path = dir.path().join(year).join("sales.json");
        std::fs::write(&path, format!("[{{\"id\":{year},\"Source_File\":\"x\"}}]"))?;
        paths.push(path);
    }
    let (mut app, mut events) = workspace().await?;
    combine(&mut app, &mut events, paths.clone()).await?;
    assert!(app.files.differences.is_empty());
    let _ = app.update(message(Action::Origin(true)));
    finish(&mut app, &mut events).await?;
    assert_eq!(names(&app), ["source_file_2", "id", "Source_File"]);
    // Both files are called sales.json, so the column holds the full path.
    let sql = app.files.query().ok_or("No SQL")?;
    assert!(
        sql.starts_with("SELECT \"source_file_2\", * EXCLUDE (\"source_file_2\")\nFROM read_json_auto("),
        "{sql}"
    );
    let _ = app.update(message(Action::Query));
    let _ = app.update(Message::Run(crate::editor::RunScope::All));
    next(&mut app, &mut events).await?;
    let sources: Vec<_> = app.tab().grid.rows().iter().map(|r| r[0].to_text()).collect();
    assert_eq!(
        sources,
        paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
async fn incompatible_files_explain_why_and_can_be_left_out() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (mut app, mut events) = workspace().await?;
    let mut paths = Vec::new();
    for (name, columns) in [("a", "1 id, {'k': 1} o"), ("b", "2 id, 5 o"), ("c", "3 id")] {
        let path = dir.path().join(format!("{name}.parquet"));
        let id = app.next_query_id;
        app.next_query_id += 1;
        let sql = format!("COPY (SELECT {columns}) TO {} (FORMAT PARQUET)", literal(&path)?);
        assert!(app.send(Request::Execute { id, sql }));
        next(&mut app, &mut events).await?;
        paths.push(path);
    }
    let failed = combine(&mut app, &mut events, paths).await;
    let error = failed.err().ok_or("Combined a number with a struct")?.to_string();
    assert!(
        error.contains("column \"o\"") && !error.contains("Possible solutions"),
        "{error}"
    );
    assert!(app.files.query().is_none());
    assert!(
        app.files.differences[0].starts_with("o: STRUCT(k INTEGER) in a.parquet; INTEGER in b.parquet."),
        "{:?}",
        app.files.differences
    );
    let _ = app.update(message(Action::Mark(1, false)));
    let _ = app.update(message(Action::Combine));
    finish(&mut app, &mut events).await?;
    assert_eq!(app.files.sample.len(), 2);

    // A file of another format is refused before running anything.
    let csv = dir.path().join("d.csv");
    std::fs::write(&csv, "other\n1\n")?;
    let _ = app.update(message(Action::Add(vec![csv.clone()])));
    finish(&mut app, &mut events).await?;
    let _ = app.update(message(Action::Mark(3, true)));
    let _ = app.update(message(Action::Combine));
    assert!(app.files.pending.is_none() && app.files.combined.is_none());
    let error = app.files.error.clone().unwrap_or_default();
    assert!(error.contains("a.parquet is Parquet and d.csv is CSV"), "{error}");

    // Files with nothing in common still combine, with a warning.
    let _ = app.update(message(Action::MarkAll(false)));
    let _ = app.update(message(Action::Combine));
    assert!(app
        .files
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("two or more"));
    let more = dir.path().join("e.csv");
    std::fs::write(&more, "id\n1\n")?;
    let _ = app.update(message(Action::Add(vec![more.clone()])));
    finish(&mut app, &mut events).await?;
    for i in [3, 4] {
        let _ = app.update(message(Action::Mark(i, true)));
    }
    let _ = app.update(message(Action::Combine));
    finish(&mut app, &mut events).await?;
    assert!(app.files.differences[0].starts_with("No column names in common"));

    // Removing a combined file goes back to a single one.
    let _ = app.update(message(Action::Remove(4)));
    finish(&mut app, &mut events).await?;
    assert!(app.files.combined.is_none() && app.files.differences.is_empty());
    assert_eq!(names(&app), ["other"]);
    assert_eq!(app.files.marked.len(), 1);

    // A file that disappears is named in the error.
    std::fs::write(&more, "id\n1\n")?;
    let _ = app.update(message(Action::Add(vec![more.clone()])));
    finish(&mut app, &mut events).await?;
    let _ = app.update(message(Action::Mark(4, true)));
    std::fs::remove_file(&more)?;
    let _ = app.update(message(Action::Combine));
    let missing = finish(&mut app, &mut events)
        .await
        .err()
        .ok_or("Read a missing file")?;
    assert!(missing.to_string().contains("e.csv"), "{missing}");
    Ok(())
}
