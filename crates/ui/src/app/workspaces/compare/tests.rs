use super::super::{App, History, Message};
use super::*;
use castordb_core::engine::Event;

fn source(id: Id) -> Source {
    Source {
        id,
        label: format!("shop-{id}.db"),
        kind: DriverKind::Sqlite,
    }
}

fn example() -> Vec<Difference> {
    vec![
        Difference {
            table: "customers".into(),
            column: Some("email".into()),
            before: None,
            after: Some("TEXT".into()),
        },
        Difference {
            table: "old\n\"orders\"".into(),
            column: None,
            before: Some("2 columns".into()),
            after: None,
        },
    ]
}

#[test]
fn filters_do_not_truncate_the_export() -> Result<(), Box<dyn std::error::Error>> {
    let report = example();
    let mut c = Comparison::new([source(2), source(3)], 7);
    c.search = " MAIL ".into();
    assert_eq!(c.matches(&report).count(), 1);
    c.filter = Some(Kind::Removed);
    assert_eq!(c.matches(&report).count(), 0);
    c.search.clear();
    assert_eq!(c.matches(&report).count(), 1);
    let mut bytes = Vec::new();
    c.pair[1].kind = DriverKind::Postgres;
    c.pair[1].label = "analyst@example.invalid:5432/preview".into();
    write_report(&mut bytes, &c.pair, &report)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(value["baseline"]["database"], "shop-2.db");
    assert_eq!(value["target"]["workspace"], 3);
    assert_eq!(value["target"]["database"], "preview");
    assert!(!value.to_string().contains("example.invalid"));
    assert_eq!(value["differences"][0]["change"], "Added");
    assert_eq!(value["differences"][1]["table"], "old\n\"orders\"");
    assert!(value["differences"][1]["after"].is_null());
    Ok(())
}

#[test]
fn only_the_matching_pair_of_replies_can_start_a_comparison() {
    let mut c = Comparison::new([source(1), source(2)], 12);
    let snapshot = || Ok(Arc::new(Schema::default()));
    assert!(c.receive(1, 13, snapshot()).is_none());
    assert!(c.receive(3, 12, snapshot()).is_none());
    assert!(c.receive(1, 10, snapshot()).is_none());
    let _ = c.receive(2, 13, snapshot());
    assert!(matches!(c.state, State::Loading([None, Some(_)])));
    let _ = c.receive(1, 12, snapshot());
    assert!(matches!(c.state, State::Computing));
    let _ = c.receive(2, 13, Err("late".into()));
    assert!(matches!(c.state, State::Computing));
}

#[test]
fn a_failed_snapshot_cannot_be_mistaken_for_an_empty_database() {
    let mut c = Comparison::new([source(1), source(2)], 12);
    let _ = c.receive(2, 13, Err("unavailable".into()));
    let _ = c.receive(1, 12, Ok(Arc::new(Schema::default())));
    assert!(matches!(c.state,State::Failed(reason) if reason.contains("shop-2.db")));
}

#[test]
fn stale_results_and_hidden_shortcuts_do_not_touch_workspaces() {
    let mut d = Desktop::from_app(App::empty(None, None, History::new(None), None));
    let _ = d.update(Action::New);
    let mut c = Comparison::new([source(1), source(2)], 21);
    c.state = State::Computing;
    d.comparison = Some(c);
    let _ = d.update(Action::Current(Message::NewTab));
    let _ = d.update(Action::Select(1));
    let _ = d.update(Action::Compare(Command::Computed(18, Ok(example().into()))));
    assert_eq!(d.current().id, 2);
    assert_eq!(d.current().app.tabs.len(), 1);
    assert!(matches!(
        d.comparison.as_ref().map(|c| &c.state),
        Some(State::Computing)
    ));
    let _ = d.update(Action::Scoped(1, Message::Engine(Event::Disconnected)));
    assert!(d.comparison.is_none());
}
