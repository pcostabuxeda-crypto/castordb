use super::*;
use std::fs;

fn desktop() -> Desktop {
    Desktop::from_app(App::empty(None, None, History::new(None), None))
}

fn draft(d: &mut Desktop, sql: &str) {
    let _ = d.update(Action::Current(Message::SelectTab(0)));
    let _ = d.update(Action::Current(Message::EditorAction(text_editor::Action::Edit(
        text_editor::Edit::Paste(Arc::new(sql.into())),
    ))));
}

fn key() -> Result<Vec<u8>, String> {
    Ok(vec![42; 32])
}

#[test]
fn session_restores_tabs_cursor_and_workspace_order_without_reconnecting() -> Result<(), String> {
    let mut d = desktop();
    draft(&mut d, "select 'é';\nselect 2");
    let app = d.active_app();
    app.connection = ConnectionState::Connected {
        kind: castordb_core::DriverKind::Sqlite,
        label: "private-name.db".into(),
    };
    app.tab_mut().query = Some(42);
    let position = editor::position_at(&app.tab().editor, 10);
    app.tab_mut().editor.move_to(text_editor::Cursor {
        position,
        selection: None,
    });
    let _ = d.update(Action::Current(Message::NewTab));
    let _ = d.update(Action::Current(Message::ToggleSidebar));
    let _ = d.update(Action::New);
    draft(&mut d, "select 'second workspace'");
    let _ = d.update(Action::Current(Message::ShowHistory(true)));
    let _ = d.update(Action::Select(1));
    let snapshot = Snapshot::capture(&d);
    let json = serde_json::to_string(&snapshot).map_err(|e| e.to_string())?;
    assert!(!json.contains("private-name") && !json.contains("query") && !json.contains("grid"));
    let mut restored = desktop();
    let _ = snapshot.restore(&mut restored);
    assert_eq!(restored.active, 0);
    assert_eq!(restored.workspaces.len(), 2);
    let app = restored.active_app();
    assert!(!app.sidebar_open && !app.home);
    assert_eq!(app.active_tab, 1);
    assert_eq!(app.next_tab_number, 3);
    assert!(matches!(app.connection, ConnectionState::Disconnected));
    assert!(app.tabs[0].query.is_none() && app.tabs[0].dirty);
    assert_eq!(app.tabs[0].editor.text(), "select 'é';\nselect 2");
    assert_eq!(editor::cursor_offset(&app.tabs[0].editor), 10);
    let second = &restored.workspaces[1].app;
    assert!(second.history_open);
    assert_eq!(second.tab().editor.text(), "select 'second workspace'");
    Ok(())
}

#[test]
fn session_recovers_files_without_overwriting_external_edits() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("orders.sql");
    fs::write(&path, "original\r\nsql")?;
    let mut d = desktop();
    d.active_app()
        .tab_mut()
        .load_file(path.clone(), "original\r\nsql");
    let mut clean = Snapshot::capture(&d);
    let tab = d.active_app().tab_mut();
    tab.editor = text_editor::Content::with_text("changed\nsql");
    tab.refresh_dirty();
    let mut edited = Snapshot::capture(&d);
    let mut restored = desktop();
    edited.read_files()?;
    let _ = edited.clone().restore(&mut restored);
    let tab = restored.active_app().tab();
    assert!(tab.dirty);
    assert_eq!(tab.file.as_ref(), Some(&path));
    assert_eq!(tab.file_contents(), "changed\r\nsql");
    fs::write(&path, "another writer")?;
    clean.read_files()?;
    let _ = clean.restore(&mut restored);
    assert_eq!(restored.active_app().tab().editor.text(), "another writer");
    assert!(!restored.active_app().tab().dirty);
    for missing in [false, true] {
        if missing {
            fs::remove_file(&path)?;
        }
        edited.read_files()?;
        let _ = edited.clone().restore(&mut restored);
        let tab = restored.active_app().tab();
        assert!(tab.file.is_none() && tab.dirty);
        assert_eq!(tab.editor.text(), "changed\nsql");
    }
    Ok(())
}

#[test]
fn session_is_encrypted_exclusive_and_rejects_corruption() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.bin");
    let store = Store::open(path.clone(), true, key)?;
    let mut d = desktop();
    draft(&mut d, "select 'unsaved text'");
    assert!(!store.write(Snapshot::capture(&d))?);
    assert!(Store::open(path.clone(), false, key).is_err());
    let first = fs::read(&path)?;
    assert!(!String::from_utf8_lossy(&first).contains("unsaved text"));
    store.write(Snapshot::capture(&d))?;
    drop(store);
    let store = Store::open(path.clone(), false, key)?;
    let mut restored = desktop();
    let _ = store.read()?.restore(&mut restored);
    assert_eq!(restored.active_app().tab().editor.text(), "select 'unsaved text'");
    let mut bytes = fs::read(&path)?;
    assert_ne!(bytes, first);
    bytes[15] ^= 1;
    fs::write(&path, &bytes)?;
    assert!(store.read().is_err());
    assert_eq!(fs::read(&path)?, bytes);
    store.disable()?;
    assert!(!path.exists());
    Ok(())
}

#[test]
fn session_skips_secrets_before_serializing() -> Result<(), Box<dyn std::error::Error>> {
    for sql in [
        "select 'mysql://user:secret",
        "alter user bob identified by 'secret'",
        "-- Pwd = 'secret'",
        "CREATE ROLE bob PASSWORD 'secret'",
        "CREATE SECRET s (TYPE s3, SECRET_KEY 'secret')",
    ] {
        let mut d = desktop();
        draft(&mut d, sql);
        let mut snapshot = Snapshot::capture(&d);
        assert!(snapshot.exclude_secrets());
        assert!(!serde_json::to_string(&snapshot)?.contains("secret"));
        assert_eq!(d.active_app().tab().editor.text(), sql);
        assert_eq!(format!("{:?}", Command::Tick), "Session");
    }
    Ok(())
}

#[test]
fn session_waits_for_last_write_and_keeps_excluded_drafts_open() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path().join("session.bin"), true, key)?;
    let mut d = desktop();
    let _ = d.update(Action::Session(Command::Enabled(Ok((Arc::new(store), false)))));
    draft(&mut d, "select 1");
    let _ = d.update(Action::Session(Command::Tick));
    assert!(d.session.writing);
    let window = window::Id::unique();
    let _ = d.update(Action::Current(Message::CloseWindow(window)));
    assert_eq!(d.session.confirm, Some(window));
    let _ = d.update(Action::Session(Command::Keep));
    assert_eq!(d.session.quitting, Some(window));
    let _ = d.update(Action::Session(Command::Written(Ok(false))));
    assert!(d.session.writing && d.session.quitting.is_some());
    let _ = d.update(Action::Session(Command::Written(Ok(true))));
    assert!(d.session.quitting.is_none() && d.current().dirty());
    let _ = d.update(Action::Current(Message::CloseWindow(window)));
    let _ = d.update(Action::Session(Command::Review));
    let _ = d.update(Action::Current(Message::CloseDiscard));
    assert!(!d.current().dirty() && d.active_app().tab().is_blank());
    assert!(d.session.writing);
    Ok(())
}

#[test]
fn a_failed_last_save_only_keeps_the_window_open_for_drafts() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(dir.path().join("session.bin"), true, key)?);
    let window = window::Id::unique();
    for (drafts, stays) in [(false, false), (true, true)] {
        let mut d = desktop();
        let _ = d.update(Action::Session(Command::Enabled(Ok((store.clone(), false)))));
        if drafts {
            draft(&mut d, "select 1");
        }
        let _ = d.update(Action::Current(Message::CloseWindow(window)));
        if drafts {
            let _ = d.update(Action::Session(Command::Keep));
        }
        assert_eq!(d.session.quitting, Some(window));
        let _ = d.update(Action::Session(Command::Written(Err("disk full".into()))));
        assert!(d.session.quitting.is_none());
        assert_eq!(d.active_app().notice.is_some(), stays);
    }
    Ok(())
}

// Windows refuses to replace a file that another program has open.
#[cfg(windows)]
#[test]
fn session_save_waits_for_a_file_in_use() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.bin");
    let store = Store::open(path.clone(), true, key)?;
    let mut d = desktop();
    store.write(Snapshot::capture(&d))?;
    // FILE_SHARE_READ | FILE_SHARE_WRITE, without FILE_SHARE_DELETE.
    let busy = fs::File::options().read(true).share_mode(3).open(&path)?;
    draft(&mut d, "select 'latest'");
    let (sender, receiver) = std::sync::mpsc::channel();
    let snapshot = Snapshot::capture(&d);
    std::thread::scope(|scope| {
        scope.spawn(|| sender.send(store.write(snapshot)));
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(busy);
    });
    receiver.recv()??;
    let saved = serde_json::to_string(&store.read()?)?;
    assert!(saved.contains("latest"));
    Ok(())
}

#[test]
fn zoom_works_while_another_screen_blocks_the_rest() {
    let mut d = desktop();
    d.session.loading = true;
    let _ = d.update(Action::Current(Message::Zoom(ui::Zoom::In)));
    assert_eq!(ui::zoom(), 110);
    assert_eq!(d.active_app().notice.as_deref(), Some("Zoom 110%"));
}

#[test]
fn session_is_opt_in_and_cli_launches_are_isolated() {
    let mut d = desktop();
    let _ = d.update(Action::Session(Command::Loaded(Ok(None))));
    assert_eq!(d.active_app().session_enabled, Some(false));
    let mut cli = desktop();
    cli.active_app().startup = Some(Startup::Local("shop.db".into()));
    let _ = cli.load_session();
    assert!(!cli.session.loading && cli.active_app().session_enabled.is_none());
}

#[test]
fn session_disable_waits_for_pending_write_and_preserves_open_tabs() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(dir.path().join("session.bin"), true, key)?);
    let mut d = desktop();
    draft(&mut d, "select 'before restart'");
    store.write(Snapshot::capture(&d))?;
    let mut reopened = desktop();
    let snapshot = store.read()?;
    let command = Command::Loaded(Ok(Some((store.clone(), snapshot))));
    assert_eq!(format!("{command:?}"), "Session");
    let _ = reopened.update(Action::Session(command));
    assert_eq!(reopened.active_app().session_enabled, Some(true));
    let _ = reopened.update(Action::New);
    let _ = reopened.update(Action::Session(Command::Tick));
    let _ = reopened.update(Action::Scoped(2, Message::SetSession(false)));
    assert!(reopened.session.writing && reopened.session.changing);
    let _ = reopened.update(Action::Session(Command::Written(Ok(false))));
    assert!(!reopened.session.writing && reopened.session.changing);
    let _ = reopened.update(Action::Session(Command::Disabled(store.disable())));
    assert!(reopened.session.store.is_none());
    assert!(reopened
        .workspaces
        .iter()
        .all(|w| w.app.session_enabled == Some(false)));
    assert_eq!(
        reopened.workspaces[0].app.tab().editor.text(),
        "select 'before restart'"
    );
    Ok(())
}
