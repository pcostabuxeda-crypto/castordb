use super::*;
use crate::app::PAGE_SIZE;
use crate::query_tab::QueryStatus;
use castordb_core::engine::{self, Event, Request};
use castordb_core::Value;
use iced::keyboard::{key::Physical, Location, Modifiers};
use iced::widget::text_editor::Content;
use tokio::sync::mpsc::UnboundedReceiver;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn receive(app: &mut App, events: &mut UnboundedReceiver<Event>) -> Result {
    let event = tokio::time::timeout(std::time::Duration::from_secs(30), events.recv())
        .await?
        .ok_or("engine stopped")?;
    let _ = app.update(Message::Engine(event));
    Ok(())
}

async fn sample() -> Result<(App, UnboundedReceiver<Event>, tempfile::TempDir)> {
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join("sample.db"),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    Ok((app, events, temp))
}

fn run(app: &mut App, sql: &str) {
    app.tab_mut().editor = Content::with_text(sql);
    let _ = app.update(Message::Run(RunScope::All));
}

fn value(app: &mut App, index: usize, value: &str) {
    let _ = app.update(msg(Action::Value(index, value.into())));
}

#[tokio::test]
async fn asks_then_runs_and_remembers_values() -> Result {
    let (mut app, mut events, _temp) = sample().await?;
    let sql = "SELECT :word AS word, count(*) FROM customers WHERE id <= :max AND ':no' <> '' -- :no";
    run(&mut app, sql);
    let id = app.next_query_id;
    assert_eq!(app.prompt.as_ref().ok_or("no prompt")?.names, ["word", "max"]);
    // Nothing behind the prompt reacts, and nothing has been sent.
    let _ = app.update(Message::NewTab);
    assert_eq!((app.tabs.len(), app.tab().query), (1, None));

    value(&mut app, 0, "O'Neil'); --");
    value(&mut app, 1, "3");
    let _ = app.update(msg(Action::Submit));
    assert!(app.prompt.is_none());
    assert_eq!(app.tab().query, Some(id));
    receive(&mut app, &mut events).await?;
    assert_eq!(
        app.tab().grid.rows()[0],
        [Value::Text("O'Neil'); --".into()), Value::Int(3)]
    );
    // The editor and History keep the query as written.
    assert_eq!(app.tab().editor.text().trim(), sql);
    assert_eq!(app.history.entry(id).ok_or("no history")?.sql, sql);

    // The next run starts from the last values; a type can be forced.
    let _ = app.update(Message::Run(RunScope::All));
    assert_eq!(app.params["max"].text, "3");
    let _ = app.update(msg(Action::Kind(0, Kind::Null)));
    let _ = app.update(msg(Action::Submit));
    receive(&mut app, &mut events).await?;
    assert_eq!(app.tab().grid.rows()[0], [Value::Null, Value::Int(3)]);

    // The prompt opens on the first field that takes text.
    let _ = app.update(Message::Run(RunScope::All));
    assert_eq!(app.first_input(&app.prompt.as_ref().ok_or("no prompt")?.names), 1);

    // Cancelling runs nothing.
    let next = app.next_query_id;
    let _ = app.update(Message::Cancel);
    let _ = app.update(msg(Action::Submit));
    assert!(app.prompt.is_none());
    assert_eq!(app.next_query_id, next);
    Ok(())
}

#[tokio::test]
async fn bad_numbers_stay_in_the_prompt_and_changes_are_still_confirmed() -> Result {
    let (mut app, mut events, _temp) = sample().await?;
    run(&mut app, "UPDATE products SET stock = :stock WHERE id = 1");
    value(&mut app, 0, "12x");
    let _ = app.update(msg(Action::Kind(0, Kind::Number)));
    let _ = app.update(msg(Action::Submit));
    let error = app.prompt.as_ref().and_then(|prompt| prompt.error.as_deref());
    assert_eq!(error, Some(":stock is not a number"));

    value(&mut app, 0, "12");
    let _ = app.update(msg(Action::Submit));
    assert!(app.prompt.is_none() && app.tab().query.is_none());
    assert_eq!(app.pending_run.as_ref().map(|run| run.operation), Some("UPDATE"));
    let _ = app.update(Message::ConfirmRun);
    receive(&mut app, &mut events).await?;
    assert!(matches!(
        app.tab().status,
        QueryStatus::Ready {
            rows_affected: Some(1),
            ..
        }
    ));

    // Explain asks for the same values and does not touch the results.
    app.tab_mut().editor = Content::with_text("SELECT * FROM products WHERE stock = :stock");
    let _ = app.update(Message::Plan(crate::plan::Action::Open));
    assert!(app.prompt.is_some() && app.tab().plan.is_none());
    let _ = app.update(msg(Action::Submit));
    receive(&mut app, &mut events).await?;
    let plan = app.tab().plan.as_ref().and_then(|plan| plan.result.as_ref());
    assert!(matches!(plan, Some(Ok(_))));

    // Losing the connection closes the question.
    let _ = app.update(Message::Run(RunScope::All));
    let _ = app.update(Message::Engine(Event::Disconnected));
    assert!(app.prompt.is_none());
    Ok(())
}

#[test]
fn the_type_follows_the_text_until_one_is_picked() {
    let kind = |text: &str| {
        Field {
            text: text.into(),
            kind: None,
        }
        .kind()
    };
    for number in ["0", "42", "-1.5", "0.25", "1e3", " 7 "] {
        assert_eq!(kind(number), Kind::Number, "{number}");
    }
    for text in ["", "08001", "-01", "2026-12-23", "Ireland", "1,5", "NaN", "null"] {
        assert_eq!(kind(text), Kind::Text, "{text}");
    }
}

#[test]
fn a_held_shortcut_does_not_accept_the_values() {
    let press = |named, modifiers, repeat| {
        let key = Key::Named(named);
        navigation(
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: Physical::Unidentified(iced::keyboard::key::NativeCode::Unidentified),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat,
            }),
            event::Status::Captured,
            window::Id::unique(),
        )
    };
    assert!(press(Named::Enter, Modifiers::COMMAND, true).is_none());
    assert!(matches!(
        press(Named::Enter, Modifiers::empty(), false),
        Some(Message::Params(Action::Submit))
    ));
    assert!(matches!(
        press(Named::Tab, Modifiers::SHIFT, false),
        Some(Message::Params(Action::Tab { backwards: true }))
    ));
    assert!(matches!(
        press(Named::Escape, Modifiers::empty(), false),
        Some(Message::Cancel)
    ));
}
