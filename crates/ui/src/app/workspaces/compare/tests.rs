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
fn markdown_reports_include_all_or_only_the_filtered_differences() {
    let mut report = example();
    report.push(Difference {
        table: "customers".into(),
        column: Some("a|b".into()),
        before: Some("TEXT".into()),
        after: Some("INTEGER".into()),
    });
    let mut c = Comparison::new([source(2), source(3)], 7);
    c.pair[1].kind = DriverKind::Postgres;
    c.pair[1].label = "analyst@example.invalid:5432/preview".into();
    c.filter = Some(Kind::Added);
    c.search = " MAIL ".into();
    c.limit = 0;
    assert_eq!(
        c.markdown(&report, true),
        "# Schema comparison\n\n\
         - **Baseline:** shop-2.db (SQLite, workspace 2)\n\
         - **Target:** preview (PostgreSQL, workspace 3)\n\
         - **Included:** 1 of 3 differences, change: Added, search: MAIL\n\n\
         ## Summary\n\n\
         | | Added | Removed | Changed |\n\
         | --- | ---: | ---: | ---: |\n\
         | Tables | 0 | 0 | 1 |\n\
         | Columns | 1 | 0 | 0 |\n\n\
         A changed table has column differences. Columns inside added or removed tables are not counted.\n\n\
         ## Differences\n\n\
         | Change | Table | Column | Baseline | Target |\n\
         | --- | --- | --- | --- | --- |\n\
         | Added | customers | email | — | TEXT |\n"
    );
    let all = c.markdown(&report, false);
    assert!(all.contains("- **Included:** all differences (3)\n"));
    assert!(all.contains("| Tables | 0 | 1 | 1 |\n| Columns | 1 | 0 | 1 |\n"));
    assert!(all.contains("| Removed | old<br>\"orders\" | *Entire table* | 2 columns | — |\n"));
    assert!(all.ends_with("| Changed | customers | a\\|b | TEXT | INTEGER |\n"));
    assert!(c.markdown(&[], false).ends_with("No differences.\n"));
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

#[test]
fn rows_match_by_the_primary_key_and_late_results_are_dropped() {
    use castordb_core::schema::Entity;
    use castordb_core::{ColumnInfo, TableRef};
    use data::{Choice, Event as Rows};
    let schema = |table: &str, columns: &[&str]| {
        Arc::new(Schema {
            tables: vec![Entity {
                table: TableRef {
                    schema: None,
                    name: table.into(),
                },
                columns: columns
                    .iter()
                    .map(|name| ColumnInfo {
                        name: (*name).into(),
                        data_type: String::new(),
                        nullable: true,
                        primary_key: name.eq_ignore_ascii_case("id"),
                    })
                    .collect(),
            }],
            ..Schema::default()
        })
    };
    let schemas = [
        schema("orders", &["id", "total", "old"]),
        schema("Orders", &["new", "Total", "ID"]),
    ];
    let mut c = Comparison::new([source(1), source(2)], 12);
    let _ = c.receive(1, 12, Ok(schemas[0].clone()));
    let _ = c.receive(2, 13, Ok(schemas[1].clone()));
    let orders = Choice(schemas[0].tables[0].table.clone());
    let _ = c.data_action(Rows::Table(0, orders), None);
    // The table with the same name is chosen too, and the columns pair by name.
    assert_eq!(c.data.pairs(), [([0, 2], true), ([1, 1], false)]);

    let (a, _a) = tokio::runtime::Runtime::new()
        .map(|runtime| runtime.block_on(async { castordb_core::engine::spawn(1) }))
        .unwrap();
    let sources = || Some([(a.clone(), DriverKind::Sqlite), (a.clone(), DriverKind::Sqlite)]);
    let done = |run| Rows::Done(run, Ok(Arc::default()));
    let _ = c.data_action(Rows::Run, sources());
    assert!(c.running());
    let _ = c.data_action(Rows::Stop, None);
    let _ = c.data_action(done(1), None);
    let _ = c.data_action(Rows::Run, sources());
    let _ = c.data_action(done(1), None);
    assert!(c.running());
    let _ = c.data_action(done(2), None);
    assert!(!c.running());

    // Swapping keeps the tables and starts again without a result.
    let mut data = c.data.carry(true);
    data.match_columns(&[schemas[1].clone(), schemas[0].clone()]);
    assert_eq!(data.pairs(), [([1, 1], false), ([2, 0], true)]);
}
