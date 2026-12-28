use castordb_core::permissions::{self, Account, Reach};
use castordb_core::{DatabaseDriver, QueryOptions, TableRef};

pub async fn run(driver: &dyn DatabaseDriver, sql: &str) {
    let mut cursor = driver.execute(sql.to_owned(), QueryOptions::new(100));
    while cursor
        .next_page()
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"))
        .is_some()
    {}
}

/// Checks `account` against one line per table: `people: SELECT, UPDATE (some columns)`.
pub async fn can(driver: &dyn DatabaseDriver, account: &str, expected: &[&str]) {
    let access = permissions::access(driver, account)
        .await
        .unwrap_or_else(|error| panic!("{account}: {error}"));
    let lines: Vec<String> = access
        .tables
        .iter()
        .map(|(table, reaches)| {
            assert_eq!(reaches.len(), access.actions.len());
            let actions = access
                .actions
                .iter()
                .zip(reaches)
                .filter_map(|(action, reach)| match reach {
                    Reach::Nothing => None,
                    Reach::SomeColumns => Some(format!("{action} (some columns)")),
                    Reach::Everything => Some((*action).to_owned()),
                });
            format!("{}: {}", table.name, actions.collect::<Vec<_>>().join(", "))
        })
        .collect();
    // In the order of the explorer. Other tests create tables meanwhile.
    let own = |table: &&TableRef| table.name.to_lowercase().starts_with("perm_");
    let explorer = driver.list_tables().await.expect("tables");
    let explorer: Vec<_> = explorer.iter().map(|info| &info.table).filter(own).collect();
    let shown: Vec<_> = access.tables.iter().map(|(table, _)| table).filter(own).collect();
    assert_eq!(shown, explorer);
    for line in expected {
        assert!(
            lines.iter().any(|found| found == line),
            "{account} {line}\n{lines:#?}"
        );
    }
}

/// Reads the accounts, which must say that they are `complete` or not, and
/// must never bring a password or its hash.
pub async fn accounts(driver: &dyn DatabaseDriver, complete: bool) -> Vec<Account> {
    let found = permissions::accounts(driver).await.expect("accounts");
    assert_eq!(found.hidden.is_none(), complete, "{:?}", found.hidden);
    assert_eq!(
        found.list.iter().filter(|account| account.current).count(),
        1,
        "{found:#?}"
    );
    found.list
}

pub fn find<'a>(accounts: &'a [Account], name: &str) -> &'a Account {
    accounts
        .iter()
        .find(|account| account.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed\n{accounts:#?}"))
}
