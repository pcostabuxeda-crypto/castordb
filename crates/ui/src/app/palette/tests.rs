use super::*;
use castordb_core::{engine::Event, DriverKind, TableInfo};
use iced::keyboard::Modifiers;

fn table(schema: &str, name: &str) -> TableInfo {
    TableInfo {
        table: TableRef {
            schema: Some(schema.into()),
            name: name.into(),
        },
        kind: TableKind::Table,
    }
}

fn workspace() -> App {
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::Engine(Event::Connected {
        kind: DriverKind::Postgres,
        label: "sample".into(),
        tables: vec![
            table("a", "order_items"),
            table("b", "order_items"),
            table("a", "products"),
        ],
    }));
    app
}

#[test]
fn shortcuts_respect_modifiers_and_case() {
    let p = Key::Character("p".into());
    assert!(matches!(
        shortcut(&p, Modifiers::COMMAND),
        Some(Message::Palette(Action::Open(Scope::Objects)))
    ));
    assert!(matches!(
        shortcut(&Key::Character("P".into()), Modifiers::COMMAND | Modifiers::SHIFT),
        Some(Message::Palette(Action::Open(Scope::All)))
    ));
    assert!(shortcut(&p, Modifiers::empty()).is_none());
    assert!(shortcut(&p, Modifiers::COMMAND | Modifiers::ALT).is_none());
}

#[test]
fn ranks_exact_prefix_substring_and_subsequence() {
    assert!(score("ord", "ord") < score("orders", "ord"));
    assert!(score("orders", "ord") < score("my_orders", "ord"));
    assert!(score("my_orders", "ord") < score("other_id", "ord"));
    assert_eq!(score("order_items", "ordit"), Some(3));
    assert_eq!(score("order_items", "ordz"), None);
}

#[test]
fn search_preserves_sql_and_resolves_qualified_names_after_catalog_refresh() {
    let mut app = workspace();
    app.tab_mut().editor = iced::widget::text_editor::Content::with_text("SELECT 17");
    app.tab_mut().refresh_dirty();
    let _ = app.update(msg(Action::Open(Scope::Objects)));
    let _ = app.update(msg(Action::Search("B.ordit".into())));
    let _ = app.update(Message::Run(crate::editor::RunScope::All));
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.next_query_id, 1);
    assert_eq!(app.palette.as_ref().unwrap().matches.len(), 1);
    let _ = app.update(Message::Engine(Event::Tables(vec![
        table("b", "order_items"),
        table("a", "products"),
    ])));
    let _ = app.update(msg(Action::Accept));
    assert!(app.palette.is_none());
    assert_eq!(app.tab().editor.text(), r#"SELECT * FROM "b"."order_items""#);
    assert_eq!(app.tabs[0].editor.text(), "SELECT 17");
    assert!(app.tabs[0].dirty);
}

#[test]
fn missing_table_never_opens_replacement_at_old_index() {
    let mut app = workspace();
    let _ = app.update(msg(Action::Open(Scope::Objects)));
    let _ = app.update(Message::Engine(Event::Tables(vec![table("c", "replacement")])));
    let _ = app.update(msg(Action::Pick(0)));
    assert!(app.tab().is_blank());
    assert_eq!(app.next_query_id, 1);
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|s| s.contains("no longer available")));
}

#[test]
fn empty_search_results_and_wrapping_navigation_are_safe() {
    let mut app = workspace();
    let _ = app.update(msg(Action::Open(Scope::Objects)));
    let _ = app.update(msg(Action::Move(-1)));
    assert_eq!(app.palette.as_ref().unwrap().selected, 2);
    let _ = app.update(msg(Action::Move(1)));
    assert_eq!(app.palette.as_ref().unwrap().selected, 0);
    let _ = app.update(msg(Action::Search("no match".into())));
    let _ = app.update(msg(Action::Move(-1)));
    let _ = app.update(msg(Action::Accept));
    assert!(app.palette.as_ref().unwrap().matches.is_empty());
    assert!(app.tab().is_blank());
    let _ = app.update(msg(Action::Close));
    assert!(app.palette.is_none());
}

#[test]
fn switching_tabs_does_not_run_another_query() {
    let mut app = workspace();
    app.tab_mut().query = Some(12);
    let _ = app.update(Message::NewTab);
    let _ = app.update(msg(Action::Open(Scope::All)));
    let _ = app.update(msg(Action::Scope(Scope::Tabs)));
    let _ = app.update(msg(Action::Pick(0)));
    assert_eq!(app.active_tab, 0);
    assert_eq!(app.tab().query, Some(12));
    assert_eq!(app.next_query_id, 1);
    assert!(app.palette.is_none());
}

#[test]
fn commands_follow_workspace_and_never_steal_a_close_prompt() {
    let mut app = workspace();
    app.sidebar_open = false;
    let _ = app.update(msg(Action::Open(Scope::Commands)));
    let _ = app.update(msg(Action::Search("history".into())));
    let _ = app.update(msg(Action::Accept));
    assert!(app.sidebar_open && app.history_open);
    let _ = app.update(msg(Action::Open(Scope::Commands)));
    let _ = app.update(Message::Engine(Event::Disconnected));
    assert!(app.palette.is_none());
    let _ = app.update(msg(Action::Open(Scope::Commands)));
    let _ = app.update(msg(Action::Search("schema".into())));
    assert!(app.palette.as_ref().unwrap().matches.is_empty());
    let _ = app.update(msg(Action::Close));
    app.pending_close = Some(app.tab().number);
    let _ = app.update(msg(Action::Open(Scope::All)));
    assert!(app.palette.is_none());
}
