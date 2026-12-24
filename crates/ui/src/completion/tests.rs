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
fn cte_names_are_local_to_the_statement_and_visible_in_definition_order() {
    let sql = "WITH recent AS (SELECT id FROM orders), totals AS (SELECT * FROM re|) SELECT * FROM later";
    assert_eq!(inserts(sql, &[]), ["recent"]);
    assert!(inserts("WITH a AS (SELECT * FROM |), b AS (SELECT 2) SELECT 1", &[]).is_empty());
    assert!(inserts("WITH recent AS (SELECT 1) SELECT 1; SELECT * FROM re|", &[]).is_empty());
    assert!(inserts("WITH recent AS (SELECT 1) SELECT * FROM public.re|", &[]).is_empty());
    assert_eq!(
        inserts("with recent as (select 1) select * from t join re|", &[]),
        ["recent"]
    );
}

#[test]
fn cte_projections_skip_expressions_and_keep_quoted_aliases() {
    let sql = r#"WITH sales AS NOT MATERIALIZED (
        SELECT DISTINCT p.id, ROUND(AVG(p.price), 2) AS "Avg price",
               'FROM, )' AS note, SUM(p.qty), p.*, /* AS fake */ p.sku
        FROM products AS p GROUP BY p.id, p.sku
    ) SELECT s.| FROM sales AS s"#;
    assert_eq!(inserts(sql, &[]), ["id", "sku", "note", r#""Avg price""#]);
    let mut editor = at(&sql.replace("s.|", "s.av|g"));
    let menu = Menu::build(&editor, &[], Some(DriverKind::Postgres), false).unwrap();
    let (edit, parens) = menu.accept(&mut editor, None).unwrap();
    assert!(!parens);
    editor.perform(edit);
    assert!(editor.text().ends_with(r#"SELECT s."Avg price" FROM sales AS s"#));
}

#[test]
fn cte_declared_columns_override_projection_even_in_recursive_queries() {
    assert_eq!(
        inserts("WITH RECURSIVE tree(id, depth) AS (SELECT 1 AS root, 0 UNION ALL SELECT t.| FROM tree t) SELECT 1", &[]),
        ["id", "depth"]
    );
    assert_eq!(
        inserts(
            "WITH x AS (SELECT 1 AS first_id UNION ALL SELECT 2 AS second_id) SELECT x.| FROM x",
            &[]
        ),
        ["first_id"]
    );
    assert_eq!(
        inserts("WITH `a b` (`a``b`) AS (SELECT 1) SELECT q.| FROM `a b` q", &[]),
        ["`a``b`"]
    );
}

#[test]
fn ctes_shadow_tables_without_loading_hidden_sources() {
    let mut tables = [node(None, "orders", &[]), node(None, "items", &[])];
    for table in &mut tables {
        table.columns = ColumnsState::NotLoaded;
    }
    let sql = "WITH orders AS (SELECT item_id AS product FROM items) SELECT o.| FROM orders o";
    let menu = Menu::build(&at(sql), &tables, Some(DriverKind::Sqlite), false).unwrap();
    assert!(menu.pending.is_empty());
    assert_eq!(menu.items.len(), 1);
    assert_eq!(menu.items[0].insert, "product");
    let wild = "WITH orders AS (SELECT * FROM items) SELECT orders.| FROM orders";
    let menu = Menu::build(&at(wild), &tables, Some(DriverKind::Sqlite), true).unwrap();
    assert!(menu.pending.is_empty());
    assert!(!menu.has_items());
}

#[test]
fn cte_joins_qualify_columns_and_keep_schema_references() {
    let tables = [node(Some("public"), "orders", &["order_id"])];
    let sql = "WITH orders AS (SELECT id AS other_id FROM products) SELECT o| FROM orders t JOIN public.orders p ON 1=1";
    let names = inserts(sql, &tables);
    assert!(names.contains(&"t.other_id".to_string()));
    assert!(names.contains(&"p.order_id".to_string()));
    assert_eq!(
        inserts("WITH a AS (SELECT p.| FROM public.orders p", &tables),
        ["order_id"]
    );
}

#[test]
fn nested_selects_keep_their_own_aliases() {
    let tables = [node(None, "products", &["sku"])];
    let sql = "WITH stock AS (SELECT id FROM items) SELECT x.| FROM stock x WHERE EXISTS (SELECT 1 FROM products x)";
    assert_eq!(inserts(sql, &tables), ["id"]);
    let nested = "WITH stock AS (SELECT id FROM items) SELECT x.id FROM stock x WHERE EXISTS (SELECT max(x.|) FROM products x)";
    assert_eq!(inserts(nested, &tables), ["sku"]);
    assert_eq!(
        inserts(
            "WITH t AS (SELECT NULL, TRUE, 42, MAX(x), id FROM x) SELECT t.| FROM t",
            &[]
        ),
        ["id"]
    );
}

#[test]
fn sql_server_ctes_preserve_bracketed_names_and_escaped_brackets() {
    let sql = "WITH [order totals] AS (SELECT SUM(amount) AS [Net ]] price] FROM orders) SELECT t.ne| FROM [order totals] AS t";
    let mut editor = at(sql);
    let menu = Menu::build(&editor, &[], Some(DriverKind::SqlServer), false).unwrap();
    assert_eq!(menu.items[0].label, "Net ] price");
    let (edit, _) = menu.accept(&mut editor, None).unwrap();
    editor.perform(edit);
    assert!(editor
        .text()
        .ends_with("SELECT t.[Net ]] price] FROM [order totals] AS t"));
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
