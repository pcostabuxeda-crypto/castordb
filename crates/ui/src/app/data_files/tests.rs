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
