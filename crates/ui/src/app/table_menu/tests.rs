use std::time::Duration;

use castordb_core::engine::{self, Event};
use castordb_core::sample::SAMPLE_FILE_NAME;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::PAGE_SIZE;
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

async fn sample(app: &mut App, folder: &std::path::Path) -> Result<UnboundedReceiver<Event>> {
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: folder.join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    until(app, &mut events, |app| !app.tables.is_empty()).await?;
    Ok(events)
}

fn info(app: &App, name: &str) -> Option<TableInfo> {
    let mut nodes = app.tables.iter();
    nodes
        .find(|node| node.info.table.name == name)
        .map(|node| node.info.clone())
}

fn choose(app: &mut App, name: &str, choice: Choice) {
    let target = info(app, name).expect("the table");
    for action in [
        Action::Target(target),
        Action::At(Point::new(90.0, 300.0)),
        Action::Choose(choice),
    ] {
        let _ = app.update(msg(action));
    }
}

/// Presses the button of the question and runs what it runs.
async fn answer(app: &mut App) -> Result<std::result::Result<(), String>> {
    let engine = app.engine.clone().ok_or("engine")?;
    let Some(Popup::Ask(question)) = &app.table_menu else {
        return Err("no question".into());
    };
    let sql = question.sql.clone();
    let _ = app.update(msg(Action::Run));
    let result = design::run(engine, sql).await.map_err(|error| error.to_string());
    let _ = app.update(msg(Action::Done(result.clone())));
    Ok(result)
}

const EMPTY: Choice = Choice::Remove(Removal::Empty);
const DROP: Choice = Choice::Remove(Removal::Drop);

#[tokio::test]
async fn a_table_is_emptied_and_dropped_after_asking() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let app = &mut app;
    let events = &mut sample(app, temp.path()).await?;

    // Another table points to it: the engine refuses and the question says why.
    choose(app, "customers", EMPTY);
    assert!(answer(app).await?.is_err());
    let error = match &app.table_menu {
        Some(Popup::Ask(question)) => question.error.clone(),
        _ => None,
    };
    assert!(error.is_some_and(|error| error.contains("FOREIGN KEY")));

    // Nothing else runs behind the question, and Escape closes it.
    let tabs = app.tabs.len();
    let _ = app.update(Message::NewTab);
    assert_eq!(app.tabs.len(), tabs);
    let _ = app.update(Message::Cancel);
    assert!(app.table_menu.is_none());

    // A preview of the table shows that it has no rows left.
    let index = app
        .tables
        .iter()
        .position(|node| node.info.table.name == "order_items");
    let _ = app.update(Message::OpenTable(index.ok_or("order_items")?));
    until(app, events, |app| !app.tab().is_busy()).await?;
    assert!(!app.tab().grid.rows().is_empty());
    choose(app, "order_items", EMPTY);
    answer(app).await??;
    assert!(app.table_menu.is_none());
    until(app, events, |app| {
        app.changed_table.is_none() && !app.tab().is_busy()
    })
    .await?;
    assert!(app.tab().grid.rows().is_empty());
    assert_eq!(app.notice.as_deref(), Some("Emptied order_items"));

    // The list goes without the dropped ones by itself.
    let view = app.tables.iter().find(|node| node.info.kind == TableKind::View);
    let view = view.ok_or("a view")?.info.table.name.clone();
    for name in [view.as_str(), "order_items"] {
        choose(app, name, DROP);
        answer(app).await??;
        until(app, events, |app| app.changed_table.is_none()).await?;
        assert!(info(app, name).is_none(), "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn the_menu_offers_only_what_can_be_done() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let app = &mut app;
    let events = &mut sample(app, temp.path()).await?;
    use Choice::*;
    assert_eq!(
        choices(false, true),
        [Open, Structure, CopyName, Modify, EMPTY, DROP]
    );
    assert_eq!(choices(true, true), [Open, Structure, CopyName, DROP]);
    assert_eq!(choices(false, false), [Open, Structure, CopyName]);

    // A click elsewhere closes it, and so does Escape.
    let target = info(app, "orders").ok_or("orders")?;
    let _ = app.update(msg(Action::At(Point::ORIGIN)));
    assert!(app.table_menu.is_none(), "a right click beside the tables");
    let _ = app.update(msg(Action::Target(target)));
    let _ = app.update(Message::Cancel);
    assert!(app.table_menu.is_none());

    // The form opens by itself when the structure arrives.
    choose(app, "orders", Modify);
    until(app, events, |app| app.designer.is_some()).await?;
    let _ = app.update(Message::Designer(crate::designer::Action::Close));

    // An open transaction comes first.
    until(app, events, App::can_begin).await?;
    let _ = app.update(Message::Transaction(super::super::transaction::Action::Begin));
    choose(app, "orders", EMPTY);
    assert!(app.table_menu.is_none());
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("transaction")));

    app.transaction = None;
    app.safety.read_only = true;
    choose(app, "orders", DROP);
    assert!(app.table_menu.is_none());
    Ok(())
}

#[test]
fn a_menu_stays_inside_the_window() {
    let (menu, window) = (Size::new(200.0, 180.0), Size::new(800.0, 500.0));
    assert_eq!(
        inside(Point::new(90.0, 200.0), menu, window),
        Point::new(90.0, 200.0)
    );
    assert_eq!(
        inside(Point::new(700.0, 490.0), menu, window),
        Point::new(600.0, 320.0)
    );
    assert_eq!(
        inside(Point::new(9.0, 90.0), menu, Size::new(100.0, 100.0)),
        Point::ORIGIN
    );
}

#[test]
fn one_escape_closes_the_menu_from_the_filter() {
    let key = Key::Named(Named::Escape);
    let event = iced::Event::Keyboard(keyboard::Event::KeyPressed {
        key: key.clone(),
        modified_key: key,
        physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
        text: None,
        repeat: false,
    });
    // The filter takes the key to release its focus.
    assert!(matches!(
        navigation(event, event::Status::Captured, window::Id::unique()),
        Some(Message::Cancel)
    ));
}

#[tokio::test]
async fn a_right_click_counts_from_the_corner_of_the_explorer() -> Result<()> {
    use iced::advanced::renderer::Headless;
    let renderer = Renderer::new(Font::DEFAULT, iced::Pixels(16.0), Some("tiny-skia"));
    let renderer = renderer.await.ok_or("Missing headless renderer")?;
    // The bar of the workspaces is above the explorer and the menu.
    let explorer = pointer(space().width(200).height(300));
    let mut view: Element<'_, Message> = iced::widget::column![space().height(41), explorer].into();
    let mut tree = Tree::new(view.as_widget());
    let window = Size::new(400.0, 400.0);
    let limits = layout::Limits::new(Size::ZERO, window);
    let node = view.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let mut messages = Vec::new();
    view.as_widget_mut().update(
        &mut tree,
        &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        Layout::new(&node),
        mouse::Cursor::Available(Point::new(50.0, 141.0)),
        &renderer,
        &mut iced::advanced::clipboard::Null,
        &mut Shell::new(&mut messages),
        &Rectangle::with_size(window),
    );
    assert!(matches!(
        messages.as_slice(),
        [Message::TableMenu(Action::At(point))] if *point == Point::new(50.0, 100.0)
    ));
    Ok(())
}
