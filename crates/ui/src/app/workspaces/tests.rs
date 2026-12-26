use super::*;
use castordb_core::Value;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn desktop() -> Desktop {
    Desktop::from_app(App::empty(None, None, History::new(None), None))
}

fn paste(sql: &str) -> Message {
    Message::EditorAction(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(
        sql.into(),
    ))))
}

async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Result<Event> {
    Ok(tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await?
        .ok_or("Engine stopped")?)
}

#[test]
fn starting_duckdb_keeps_the_current_connection_alive() {
    let mut d = desktop();
    d.active_app().connection = ConnectionState::Connected {
        kind: castordb_core::DriverKind::Sqlite,
        label: "shop.db".into(),
    };
    let _ = d.update(Action::Scoped(1, Message::DuckDbMemory));
    assert_eq!(d.workspaces.len(), 2);
    assert!(matches!(
        d.workspaces[0].app.connection,
        ConnectionState::Connected { .. }
    ));
    assert_eq!(d.current().app.startup, Some(Startup::Local(":memory:".into())));
}

#[tokio::test]
async fn concurrent_queries_keep_results_local_and_share_one_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut d = desktop();
    let mut pending = Vec::new();
    for (name, sql) in [("store.db", "SELECT 11"), ("warehouse.db", "SELECT 22")] {
        let path = dir.path().join(name);
        std::fs::File::create(&path)?;
        let (engine, mut events) = engine::spawn(PAGE_SIZE);
        let id = d.current().id;
        let _ = d.update(Action::Scoped(id, Message::EngineReady(engine)));
        let _ = d.update(Action::Current(Message::FilePicked(Some(path))));
        let event = next(&mut events).await?;
        assert!(matches!(event, Event::Connected { .. }));
        let _ = d.update(Action::Scoped(id, Message::Engine(event)));
        let _ = d.update(Action::Current(paste(sql)));
        let _ = d.update(Action::Current(Message::Run(RunScope::All)));
        pending.push((id, events));
        if id == 1 {
            let _ = d.update(Action::Current(Message::FilterTables("customers".into())));
            let _ = d.update(Action::Scoped(id, Message::NewProfile));
        }
    }
    assert_eq!(d.current().id, 2);
    assert!(d.workspaces.iter().all(Workspace::busy));
    let _ = d.update(Action::Close(2));
    assert_eq!(d.workspaces.len(), 2);
    // Deliver both pages while their originating workspace is in the background.
    for (id, mut events) in pending {
        let page = next(&mut events).await?;
        assert!(matches!(page, Event::Page { .. }));
        let _ = d.update(Action::Scoped(id, Message::Engine(page)));
        assert_eq!(d.current().busy(), id == 1);
        let _ = d.update(Action::Select(id));
        let app = &d.current().app;
        assert_eq!(app.tab().grid.rows()[0][0], Value::Int(11 * id as i64));
        assert_eq!(app.filter, if id == 1 { "customers" } else { "" });
    }
    let history = &d.current().app.history.entries;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].connection, "warehouse.db");
    assert_eq!(history[0].sql, "SELECT 22");
    assert_eq!(history[1].connection, "store.db");
    assert_eq!(history[1].sql, "SELECT 11");
    Ok(())
}

#[test]
fn closing_the_window_checks_dirty_tabs_in_other_workspaces() {
    let mut d = desktop();
    let _ = d.update(Action::Current(paste("SELECT 1")));
    let _ = d.update(Action::New);
    let _ = d.update(Action::Current(paste("SELECT 2")));
    let _ = d.update(Action::Current(Message::CloseWindow(window::Id::unique())));
    assert_eq!(d.current().app.pending_close, Some(1));
    let _ = d.update(Action::Select(1));
    assert_eq!(d.current().id, 2);
    let _ = d.update(Action::Current(Message::CloseDiscard));
    assert_eq!(d.current().id, 1);
    assert_eq!(d.current().app.pending_close, Some(1));
    let _ = d.update(Action::Current(Message::CloseCancel));
    assert_eq!(d.current().app.tab().editor.text(), "SELECT 1");
    assert!(d.current().app.closing.is_none());
    assert_eq!(d.workspaces.len(), 2);
}

#[test]
fn closing_only_one_workspace_preserves_profiles_and_ignores_late_results() {
    let mut d = desktop();
    let _ = d.update(Action::Current(paste("SELECT 1")));
    let _ = d.update(Action::New);
    let _ = d.update(Action::Select(1));
    let _ = d.update(Action::Close(1));
    assert_eq!(d.workspaces.len(), 2);
    let _ = d.update(Action::Current(Message::CloseDiscard));
    assert_eq!(d.workspaces.len(), 1);
    assert_eq!(d.current().id, 2);
    let _ = d.update(Action::New);
    assert_eq!(d.current().id, 3);
    let _ = d.update(Action::Scoped(
        1,
        Message::Engine(Event::ConnectFailed("late error".into())),
    ));
    assert!(d.current().app.notice.is_none());
    let profile = Profile {
        name: "Shop".into(),
        folder: String::new(),
        safety: Default::default(),
        id: "shop".into(),
        save_password: false,
        target: profiles::Target::Sqlite {
            path: "shop.db".into(),
        },
    };
    let _ = d.update(Action::Scoped(
        1,
        Message::ProfilesLoaded(Ok(vec![profile.clone()])),
    ));
    let _ = d.update(Action::Select(2));
    assert_eq!(d.current().app.profiles, [profile]);
}

#[test]
fn finishing_close_on_only_workspace_does_not_panic() {
    let mut d = desktop();
    assert_eq!(d.workspaces.len(), 1);
    d.active_app().closing = Some(CloseTarget::Workspace);
    let _ = d.finish(Task::none());
    assert_eq!(d.workspaces.len(), 1);
    assert_eq!(d.active, 0);
}
