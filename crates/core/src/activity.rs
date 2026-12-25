//! Queries that are running on the server now, from every client.
use crate::{DatabaseDriver, DbError};

/// Longest SQL text to read per query. The list is read again every few seconds.
pub(crate) const MAX_SQL: usize = 2_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    /// The process, session or query the server knows it by.
    pub id: String,
    pub user: String,
    pub database: String,
    /// The program and address it comes from.
    pub client: String,
    pub seconds: f64,
    /// What it is doing or waiting for, if the server says.
    pub state: String,
    pub sql: String,
}

/// Stops `query` if it is still running. Servers reuse ids: by now, the same
/// one can belong to another query, which must not be stopped.
pub async fn stop(driver: &dyn DatabaseDriver, query: &Running) -> Result<(), DbError> {
    if driver.is_read_only() {
        return Err(DbError::Edit("A read-only connection cannot stop queries."));
    }
    let now = driver.running_queries().await?;
    if !now.iter().any(|other| same(query, other)) {
        return Err(DbError::Finished);
    }
    driver.stop_query(&query.id).await
}

fn same(old: &Running, now: &Running) -> bool {
    // MySQL counts whole seconds, so allow for one that has not ticked yet.
    old.id == now.id && old.sql == now.sql && now.seconds >= old.seconds - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_id_is_another_query() {
        let old = Running {
            id: "7".into(),
            user: String::new(),
            database: String::new(),
            client: String::new(),
            seconds: 30.0,
            state: String::new(),
            sql: "SELECT 1".into(),
        };
        let later = |seconds, sql: &str| Running {
            seconds,
            sql: sql.into(),
            ..old.clone()
        };
        assert!(same(&old, &later(32.0, "SELECT 1")));
        assert!(!same(&old, &later(0.1, "SELECT 1")), "the same SQL, run again");
        assert!(!same(&old, &later(32.0, "SELECT 2")));
    }
}
