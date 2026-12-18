//! The generated sample database: content, integrity and reuse.

use std::sync::Arc;

use castordb_core::sample::{self, ensure_sample_db};
use castordb_core::{connect, ConnectionConfig, DatabaseDriver, QueryOptions, Value};

async fn scalar(driver: &Arc<dyn DatabaseDriver>, sql: &str) -> Value {
    let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(10));
    let page = cursor.next_page().await.expect("query").expect("page");
    page.rows[0][0].clone()
}

#[tokio::test]
async fn sample_database_is_complete_consistent_and_reused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nested").join(sample::SAMPLE_FILE_NAME);

    let first = ensure_sample_db(&path).await.expect("create sample");
    assert!(first.created);
    eprintln!("sample database generated in {:?}", first.elapsed);
    assert!(!path.with_extension("db.partial").exists());

    let driver = connect(&ConnectionConfig::Sqlite { path: path.clone() })
        .await
        .expect("connect");
    let tables: Vec<_> = driver
        .list_tables()
        .await
        .expect("tables")
        .into_iter()
        .map(|t| t.table.name)
        .collect();
    assert_eq!(
        tables,
        ["customers", "order_items", "order_totals", "orders", "products"]
    );

    let expected = [
        ("customers", sample::CUSTOMERS),
        ("products", sample::PRODUCTS),
        ("orders", sample::ORDERS),
        ("order_items", sample::ORDERS * sample::ITEMS_PER_ORDER),
    ];
    for (table, rows) in expected {
        let count = scalar(&driver, &format!("SELECT count(*) FROM {table}")).await;
        assert_eq!(count, Value::Int(i64::from(rows)), "{table}");
    }

    // Every foreign key points at an existing row.
    let mut cursor = driver.execute("PRAGMA foreign_key_check".into(), QueryOptions::new(10));
    let page = cursor.next_page().await.expect("check").expect("page");
    assert!(page.rows.is_empty(), "dangling references: {:?}", page.rows);

    // NULLs are present, to show how the grid displays them.
    let null_notes = scalar(&driver, "SELECT count(*) FROM customers WHERE notes IS NULL").await;
    assert_eq!(null_notes, Value::Int(i64::from(sample::CUSTOMERS / 4)));
    driver.close().await;

    let second = ensure_sample_db(&path).await.expect("reuse sample");
    assert!(!second.created);
}
