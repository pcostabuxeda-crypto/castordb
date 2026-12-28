use std::time::Duration;

use castordb_core::engine::{self, Event, Request};
use castordb_core::sample::SAMPLE_FILE_NAME;
use castordb_core::Value;
use iced::widget::text_editor;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::{RunScope, PAGE_SIZE};
use super::*;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Gives the app its events until `done`.
async fn until(
    app: &mut App,
    events: &mut UnboundedReceiver<Event>,
    done: impl Fn(&App) -> bool,
) -> Result<()> {
    while !done(app) {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv())
            .await?
            .ok_or("Engine stopped")?;
        let _ = app.update(Message::Engine(event));
    }
    Ok(())
}

async fn run(app: &mut App, events: &mut UnboundedReceiver<Event>, sql: &str) -> Result<()> {
    app.tab_mut().editor = text_editor::Content::with_text(sql);
    let _ = app.update(Message::Run(RunScope::All));
    until(app, events, |app| !app.tab().is_busy()).await
}

async fn customers(app: &mut App, events: &mut UnboundedReceiver<Event>) -> Result<Value> {
    run(app, events, "SELECT count(*) FROM customers").await?;
    Ok(app.tab().grid.rows()[0][0].clone())
}

fn state(app: &App) -> Option<State> {
    app.transaction.as_ref().map(|transaction| transaction.state)
}

const ADD: &str = "INSERT INTO customers (name, email, country, signup_date) VALUES ('Ada', 'ada@example.com', 'ES', '2026-12-26')";

#[tokio::test]
async fn changes_wait_for_commit_and_leaving_waits_for_the_user() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let app = &mut app;
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let events = &mut events;
    assert!(!app.can_begin());
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    until(app, events, App::can_begin).await?;
    let before = customers(app, events).await?;

    // Rolling back. SQLite closes the open results first, which cannot load more.
    run(app, events, "SELECT * FROM customers").await?;
    assert!(app.tab().grid.has_more());
    let _ = app.update(msg(Action::Begin));
    until(app, events, |app| state(app) == Some(State::Open)).await?;
    assert!(app.tab().grid.row_count() > 0 && !app.tab().grid.has_more());
    run(app, events, ADD).await?;
    assert_ne!(customers(app, events).await?, before);
    let _ = app.update(Message::Edit(crate::editing::Action::Start));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|s| s.contains("Commit or roll back")));
    let _ = app.update(msg(Action::RollBack));
    until(app, events, App::can_begin).await?;
    assert_eq!(customers(app, events).await?, before);

    // Disconnecting asks first, and "Cancel" stays.
    let _ = app.update(msg(Action::Begin));
    run(app, events, ADD).await?;
    let _ = app.update(Message::Disconnect);
    assert!(app.leaving.is_some());
    assert!(matches!(app.connection, ConnectionState::Connected { .. }));
    let _ = app.update(msg(Action::Stay));
    assert!(app.leaving.is_none() && app.in_transaction());

    // Closing the window asks about the unsaved SQL first, then about the transaction.
    app.tab_mut().refresh_dirty();
    let _ = app.update(Message::CloseWindow(iced::window::Id::unique()));
    assert!(app.pending_close.is_some() && !app.asks_before_leaving());
    let _ = app.update(Message::CloseDiscard);
    assert!(app.pending_close.is_none() && app.asks_before_leaving());
    let _ = app.update(msg(Action::Stay));

    // After the answer it goes on, with the changes saved.
    let _ = app.update(Message::Disconnect);
    let _ = app.update(msg(Action::Commit));
    until(app, events, |app| {
        matches!(app.connection, ConnectionState::Disconnected)
    })
    .await?;
    assert!(app.transaction.is_none());
    Ok(())
}

#[test]
fn a_transaction_that_ended_by_itself_waits_to_be_closed() {
    let (mut app, _) = App::with_startup(None);
    let (handle, _events) = tokio::runtime::Runtime::new()
        .map(|runtime| runtime.block_on(async { engine::spawn(PAGE_SIZE) }))
        .expect("runtime");
    app.engine = Some(handle);
    app.connection = ConnectionState::Connected {
        kind: DriverKind::DuckDb,
        label: "shop.duckdb".into(),
    };
    let _ = app.on_transaction(Status::Opened);
    app.leaving = Some(Box::new(Message::Disconnect));
    let _ = app.on_transaction(Status::Ended { failed: true });
    assert!(state(&app) == Some(State::Over));
    // The user has to see it before leaving, but nothing is left to lose.
    assert!(app.leaving.is_none() && !app.in_transaction() && !app.can_begin());
    let _ = app.on_transaction(Status::RolledBack);
    assert!(app.can_begin() && app.notice.is_none());

    // News that crosses with a pressed button does not enable it again.
    let _ = app.on_transaction(Status::Opened);
    app.transaction = Some(Transaction {
        state: State::Committing,
        note: None,
    });
    let _ = app.on_transaction(Status::Restarted { failed: false });
    assert!(state(&app) == Some(State::Committing));
}

#[tokio::test]
async fn the_explorer_follows_scripts_that_change_tables() -> Result<()> {
    let listed = |app: &App, name: &str| app.tables.iter().any(|node| node.info.table.name == name);
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let app = &mut app;
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let events = &mut events;
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    until(app, events, App::can_begin).await?;

    // Also when a later statement fails, as the first one stays.
    run(app, events, "CREATE TABLE made (id INTEGER); SELECT * FROM nope").await?;
    until(app, events, |app| listed(app, "made")).await?;

    // A transaction hides its changes until the commit.
    let _ = app.update(msg(Action::Begin));
    until(app, events, |app| state(app) == Some(State::Open)).await?;
    run(app, events, "DROP TABLE made; CREATE TABLE later (id INTEGER)").await?;
    let _ = app.update(Message::ConfirmRun);
    until(app, events, |app| !app.tab().is_busy()).await?;
    assert!(app.stale_tables && listed(app, "made"));
    let _ = app.update(msg(Action::Commit));
    until(app, events, |app| listed(app, "later")).await?;
    assert!(!app.stale_tables && !listed(app, "made"));
    assert_eq!(app.notice.as_deref(), Some("Changes committed."));
    Ok(())
}
