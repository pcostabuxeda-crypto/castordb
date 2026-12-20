use castordb_core::edits::{Change, EditPlan, Fields};
use castordb_core::{DatabaseDriver, QueryOptions, Row, TableRef, Value};

async fn read(driver: &dyn DatabaseDriver, table: &TableRef) -> Vec<Row> {
    let sql = format!("{} ORDER BY id LIMIT 2", table.preview_sql());
    let mut cursor = driver.execute(sql, QueryOptions::new(10));
    cursor.next_page().await.unwrap().unwrap().rows
}

pub async fn exercise_edits(driver: &dyn DatabaseDriver, schema: Option<String>) {
    let table = TableRef {
        name: "people".into(),
        schema,
    };
    let columns = driver.list_columns(&table).await.unwrap();
    let rows = read(driver, &table).await;
    let tricky = Value::Text("O'Brien\\'); DELETE FROM people; --".into());
    let update = Fields::from([(1, tricky.clone()), (2, Value::Null)]);
    let insert = Fields::from([(0, Value::Text("2".into())), (1, Value::Text("".into()))]);
    let build = |changes| EditPlan::new(driver.kind(), &table, &columns, changes).unwrap();
    let batch = build(vec![
        Change::Update(&rows[0], &update),
        Change::Delete(&rows[1]),
        Change::Insert(&insert),
    ]);
    assert!(!format!("{batch:?}").contains("Brien"));
    driver.apply_edits(&batch).await.unwrap();
    let saved = read(driver, &table).await;
    assert_eq!(saved[0][1], tricky);
    assert_eq!(saved[0][2], Value::Null);
    assert_eq!(saved[1][1], Value::Text(String::new()));

    // The second statement has a stale snapshot. Neither delete may persist.
    let stale = build(vec![Change::Delete(&saved[1]), Change::Delete(&rows[0])]);
    assert!(driver
        .apply_edits(&stale)
        .await
        .unwrap_err()
        .to_string()
        .contains("one affected row"));
    assert_eq!(read(driver, &table).await, saved);

    // Reusing key 2 violates the PK constraint after an otherwise valid delete.
    let duplicate = build(vec![Change::Delete(&saved[0]), Change::Insert(&insert)]);
    assert!(driver.apply_edits(&duplicate).await.is_err());
    assert_eq!(read(driver, &table).await, saved);
}

/// Runs `sql` as written and after formatting it every way the editor can,
/// and checks that each version returns the same columns and rows.
pub async fn formatting_keeps_results(driver: &dyn DatabaseDriver, queries: &[&str]) {
    use castordb_core::format::{format, FormatOptions, KeywordCase};
    async fn run(driver: &dyn DatabaseDriver, sql: String) -> Vec<(Vec<String>, Vec<Row>)> {
        let mut cursor = driver.execute(sql.clone(), QueryOptions::new(1000));
        let mut pages = Vec::new();
        while let Some(page) = cursor
            .next_page()
            .await
            .unwrap_or_else(|error| panic!("{error}\n{sql}"))
        {
            let names = page.columns.iter().map(|column| column.name.clone()).collect();
            pages.push((names, page.rows));
        }
        pages
    }
    for sql in queries {
        let expected = run(driver, (*sql).to_owned()).await;
        assert!(!expected.is_empty(), "{sql}");
        for (indent, keywords) in [(2, KeywordCase::Upper), (4, KeywordCase::Lower)] {
            let formatted = format(sql, FormatOptions { indent, keywords });
            assert_ne!(&formatted, sql);
            assert_eq!(run(driver, formatted.clone()).await, expected, "\n{formatted}");
        }
    }
}
