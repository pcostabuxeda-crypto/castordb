use super::*;
use castordb_core::{ColumnInfo, TableInfo, TableKind};

fn node(schema: Option<&str>, table: &str, columns: &[&str]) -> TableNode {
    let mut node = TableNode::new(TableInfo {
        table: TableRef {
            name: table.into(),
            schema: schema.map(str::to_string),
        },
        kind: TableKind::Table,
    });
    node.columns = ColumnsState::Loaded(
        columns
            .iter()
            .map(|name| ColumnInfo {
                name: name.to_string(),
                data_type: "TEXT".into(),
                primary_key: false,
                nullable: true,
            })
            .collect(),
    );
    node
}

fn at(marker: &str) -> Content {
    let (left, right) = marker.split_once('|').unwrap();
    let mut content = Content::with_text(&format!("{left}{right}"));
    content.move_to(Cursor {
        position: Position {
            line: left.matches('\n').count(),
            column: left.rsplit('\n').next().unwrap().len(),
        },
        selection: None,
    });
    content
}

fn inserts(marker: &str, tables: &[TableNode]) -> Vec<String> {
    Menu::build(&at(marker), tables, Some(DriverKind::Postgres), true)
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.insert)
        .collect()
}

#[test]
fn alias_can_follow_the_caret_and_is_local_to_the_statement() {
    let tables = [
        node(None, "orders", &["order_id"]),
        node(None, "people", &["name", "note"]),
    ];
    assert_eq!(
        inserts("SELECT * FROM orders p; SELECT p.n| FROM people AS p", &tables),
        ["name", "note"]
    );
    assert_eq!(
        inserts("SELECT o.| FROM people p JOIN orders o ON o.id = p.id", &tables),
        ["order_id"]
    );
    assert_eq!(inserts("SELECT people.na|", &tables), ["name"]);
    assert!(inserts("SELECT wrong.| FROM people p", &tables).is_empty());
}

#[test]
fn schemas_and_quoted_identifiers_are_inserted_only_once() {
    let tables = [
        node(Some("Sales"), "Items \"A\"", &["order", "Net price"]),
        node(Some("public"), "items", &["id"]),
    ];
    assert_eq!(
        inserts(r#"SELECT * FROM "Sales".it|"#, &tables),
        [r#""Items ""A""""#]
    );
    assert_eq!(inserts(r#"SELECT * FROM public.it|"#, &tables), ["items"]);
    assert_eq!(
        inserts(r#"SELECT i.| FROM "Sales"."Items ""A""" i"#, &tables),
        [r#""order""#, r#""Net price""#]
    );
}

#[test]
fn ignores_literals_comments_parameters_and_selected_text() {
    for s in [
        "SELECT 'foo|'",
        "SELECT $$test|$$",
        "/* outer /* nested */ |",
        "SELECT 1 -- comment|",
        "SELECT $1|",
        "SELECT 3.14|",
        "SELECT \"na|me\"",
    ] {
        assert!(Menu::build(&at(s), &[], None, true).is_none(), "{s}");
    }
    let mut editor = at("SEL|");
    editor.perform(text_editor::Action::SelectAll);
    assert!(Menu::build(&editor, &[], None, true).is_none());
}

#[test]
fn insertion_preserves_unicode_suffix_and_adjacent_sql() {
    let mut editor = at("SELECT 'à';\nSEL|ect name FROM people;");
    let menu = Menu::build(&editor, &[], None, true).unwrap();
    let (action, parens) = menu.accept(&mut editor, None).unwrap();
    editor.perform(action);
    assert!(!parens);
    assert_eq!(editor.text(), "SELECT 'à';\nSELECT name FROM people;");
}

#[test]
fn completing_before_a_clause_does_not_consume_the_clause() {
    let mut editor = at("SELECT |FROM people");
    let tables = [node(None, "people", &["name"])];
    let menu = Menu::build(&editor, &tables, None, true).unwrap();
    assert_eq!(menu.items[0].insert, "name");
    let (action, _) = menu.accept(&mut editor, None).unwrap();
    editor.perform(action);
    assert_eq!(editor.text(), "SELECT name FROM people");
    assert!(Menu::build(&at("select|"), &[], None, false).is_none());
}

#[test]
fn duckdb_table_functions_complete_in_from() {
    let editor = at("SELECT * FROM read_p|");
    let menu = Menu::build(&editor, &[], Some(DriverKind::DuckDb), false).unwrap();
    assert_eq!(menu.items[0].insert, "READ_PARQUET");
    assert!(Menu::build(&editor, &[], Some(DriverKind::Sqlite), false).is_none());
}

#[test]
fn dialect_navigation_and_functions() {
    assert!(inserts("SELECT stri|", &[]).contains(&"STRING_AGG".into()));
    let mut editor = at("SELECT ifn|");
    let menu = Menu::build(&editor, &[], Some(DriverKind::Sqlite), false).unwrap();
    let (action, parens) = menu.accept(&mut editor, None).unwrap();
    editor.perform(action);
    assert!(parens);
    assert_eq!(editor.text(), "SELECT IFNULL()");
    let mut editor = at("SELECT cou|(*)");
    let mut menu = Menu::build(&editor, &[], None, true).unwrap();
    menu.navigate(false);
    assert_eq!(menu.selected, menu.items.len() - 1);
    menu.navigate(true);
    let (action, parens) = menu.accept(&mut editor, None).unwrap();
    editor.perform(action);
    assert!(!parens);
    assert_eq!(editor.text(), "SELECT COUNT(*)");
}

#[test]
fn only_requests_missing_metadata_in_scope() {
    let mut tables = [node(None, "orders", &[]), node(None, "products", &[])];
    for table in &mut tables {
        table.columns = ColumnsState::NotLoaded;
    }
    let editor = at("SELECT * FROM products p WHERE p.|");
    let menu = Menu::build(&editor, &tables, Some(DriverKind::Sqlite), false).unwrap();
    assert_eq!(menu.pending, [tables[1].info.table.clone()]);
    assert!(!menu.has_items());
    let missing = Menu::build(&at("SELECT * FROM pr|"), &tables, None, false).unwrap();
    assert!(missing.pending.is_empty());
    assert_eq!(missing.items[0].insert, "products");
}
