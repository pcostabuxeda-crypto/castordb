use super::*;
use crate::app::file_shortcut;
use iced::keyboard::Modifiers;

fn item() -> Snippet {
    Snippet {
        name: "Total orders".into(),
        description: "Number of orders by region".into(),
        folder: "Sales".into(),
        sql: "SELECT COUNT(*) FROM orders;".into(),
    }
}

fn send(app: &mut App, action: Action) {
    let _ = app.update(msg(action));
}

fn library(app: &App) -> &Library {
    app.snippets.as_ref().expect("library open")
}

fn load(app: &mut App) {
    send(app, Action::Open);
    send(app, Action::Loaded(Ok(vec![item()])));
}

#[test]
fn placeholders_are_distinct_and_expanded_once() {
    let sql = "SELECT {{a}}, {{a}}, {{b_2}}, '{\"v\":3}', {{not valid}}";
    let mut vars = variables(sql);
    assert_eq!(vars.len(), 2);
    vars[0].1 = "{{b_2}}".into();
    vars[1].1 = "café".into();
    assert_eq!(
        expand(sql, &vars).as_deref(),
        Some("SELECT {{b_2}}, {{b_2}}, café, '{\"v\":3}', {{not valid}}")
    );
    vars[0].1 = "x".repeat(MAX_SQL);
    assert!(expand(sql, &vars).is_none());
}

#[test]
fn library_round_trip_merges_identical_items_and_refuses_collisions() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("snippets.json");
    let export = dir.path().join("export.json");
    let original = vec![item()];
    store::save(&path, &[], &original)?;
    assert!(store::load(&path)? == original);
    store::write(&export, &original)?;
    assert!(store::import(&export, original.clone())? == original);
    let mut second = item();
    second.folder = "Review".into();
    let combined = store::import(&export, vec![second])?;
    assert_eq!(combined.len(), 2);
    let mut other = item();
    other.name = "total orders".into();
    other.sql = "SELECT 0".into();
    assert!(store::import(&export, vec![other]).is_err());
    store::save(&path, &original, &combined)?;
    assert!(store::save(&path, &original, &[]).is_err());
    assert!(store::load(&path)? == combined);
    std::fs::write(&path, "invalid JSON")?;
    assert!(store::save(&path, &[], &[]).is_err());
    assert_eq!(std::fs::read_to_string(&path)?, "invalid JSON");
    Ok(())
}

#[test]
fn secrets_and_invalid_templates_are_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("snippets.json");
    for sql in [
        "",
        "ALTER USER x PASSWORD 'test-only'",
        "-- mysql://a:test-only@host/db",
        "select 'pwd=test-only'",
        "ALTER LOGIN user1 WITH PASSWORD = 'test-only'",
    ] {
        let snippet = Snippet {
            sql: sql.into(),
            ..item()
        };
        assert!(snippet.validate().is_err());
        assert!(!format!("{:?}", msg(Action::Description(sql.into()))).contains("test-only"));
        let json = serde_json::json!({"version":1,"snippets":[snippet]});
        std::fs::write(&path, json.to_string())?;
        assert!(store::load(&path).is_err());
    }
    for sample in examples(None) {
        sample.validate()?;
    }
    Ok(())
}

#[test]
fn keyboard_search_from_home_opens_new_tab_without_running() {
    let (mut app, _) = App::with_startup(None);
    let shortcut = file_shortcut(&Key::Character("K".into()), Modifiers::COMMAND | Modifiers::SHIFT);
    assert!(matches!(shortcut, Some(Message::Snippets(Action::Open))));
    let id = app.next_query_id;
    load(&mut app);
    for term in ["SALes", "Total orders", "by region", "COUNT(*) FROM"] {
        send(&mut app, Action::Search(term.into()));
        assert_eq!(
            library(&app).current().map(|s| s.name.as_str()),
            Some("Total orders")
        );
    }
    send(&mut app, Action::Search("SQL Server".into()));
    assert_eq!(library(&app).matches().len(), 1);
    send(&mut app, Action::Insert);
    assert_eq!(app.tabs.len(), 2);
    assert!(app.tab().editor.text().contains("SELECT TOP"));
    assert!(app.tab().dirty);
    assert_eq!(app.next_query_id, id);
    assert!(!app.home);
}

#[test]
fn selection_is_replaced_in_one_undo_step_and_draft_is_protected() {
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::SelectTab(0));
    let before = "-- café\nSELECT 42;";
    app.tab_mut().editor = text_editor::Content::with_text(before);
    crate::editor::select(&mut app.tab_mut().editor, "-- café\n".len()..before.len());
    load(&mut app);
    send(&mut app, Action::FromEditor);
    assert_eq!(
        library(&app).draft.as_ref().map(|d| d.editor.text()).as_deref(),
        Some("SELECT 42;")
    );
    send(&mut app, Action::Close);
    assert!(library(&app).draft.is_some());
    send(&mut app, Action::Cancel);
    send(&mut app, Action::Search("Count rows by category".into()));
    send(&mut app, Action::Value(0, "region".into()));
    send(&mut app, Action::Insert);
    assert!(library(&app).error.is_some());
    let _ = app.update(Message::NewTab);
    assert_eq!(app.tabs.len(), 1);
    send(&mut app, Action::Value(1, "orders".into()));
    send(&mut app, Action::Insert);
    assert!(app.tab().editor.text().starts_with("-- café\nSELECT region,"));
    assert!(app.tab().editor.text().contains("FROM orders\nGROUP BY region"));
    let _ = app.update(Message::Undo);
    assert_eq!(app.tab().editor.text(), before);
}

#[test]
fn duplicate_names_and_failed_writes_preserve_the_draft() {
    let (mut app, _) = App::with_startup(None);
    load(&mut app);
    send(&mut app, Action::Duplicate);
    send(&mut app, Action::Name("Total orders".into()));
    send(&mut app, Action::Save);
    assert!(library(&app).error.is_some());
    send(&mut app, Action::Name("New".into()));
    send(&mut app, Action::Save);
    assert!(library(&app).busy);
    send(&mut app, Action::Written(Err("Write failed".into())));
    assert!(library(&app).draft.is_some());
    assert_eq!(library(&app).items.len(), 1);
    send(&mut app, Action::Cancel);
    send(&mut app, Action::Delete);
    assert!(library(&app).deleting);
    send(&mut app, Action::Close);
    assert!(!library(&app).deleting);
    assert_eq!(library(&app).items.len(), 1);
}
