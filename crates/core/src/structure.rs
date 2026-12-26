//! Keys, indexes, triggers and the SQL that defines one table or view.
use crate::{DbError, TableRef};

/// One key, index or trigger, with a short summary of what it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Structure {
    /// Primary, unique and foreign keys.
    pub keys: Vec<Item>,
    /// Indexes that do not belong to a key.
    pub indexes: Vec<Item>,
    pub triggers: Vec<Item>,
    /// The table or view, then its separate indexes and triggers.
    pub sql: String,
    /// The engine does not keep the original statement, so CastorDB wrote
    /// `sql` from the catalog and it can miss engine-specific options.
    pub rebuilt: bool,
    pub parts: Parts,
}

/// The same definition as [`Structure::sql`], in the pieces that a backup runs
/// at different moments. Every piece is one or more complete statements.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    /// Types and sequences that the table uses.
    pub before: Vec<String>,
    /// The table or view alone. Empty when another table creates it.
    pub create: String,
    /// Columns that take no values, because the server works them out.
    pub computed: Vec<String>,
    /// Indexes, counters and what else needs the rows.
    pub after: Vec<String>,
    /// Foreign keys, where they can be added later.
    pub links: Vec<String>,
    pub triggers: Vec<String>,
}

impl Structure {
    /// Adds a statement to `sql`, ending it when the engine left that out.
    pub(crate) fn push_sql(&mut self, statement: &str) {
        let statement = ended(statement);
        if statement.is_empty() {
            return;
        }
        if !self.sql.is_empty() {
            self.sql.push_str("\n\n");
        }
        self.sql.push_str(&statement);
    }

    pub(crate) fn push_table(&mut self, statement: &str) {
        self.push_sql(statement);
        self.parts.create = ended(statement);
    }

    pub(crate) fn push_index(&mut self, statement: &str) {
        self.push_sql(statement);
        self.parts.after.push(ended(statement));
    }

    pub(crate) fn push_trigger(&mut self, statement: &str) {
        self.push_sql(statement);
        self.parts.triggers.push(ended(statement));
    }

    /// Something that this SQL leaves out.
    pub(crate) fn push_note(&mut self, note: &str) {
        let note = format!("-- {}", note.replace(['\n', '\r'], " "));
        self.sql.push_str(&format!("\n\n{note}"));
        self.parts.after.push(note);
    }
}

fn ended(statement: &str) -> String {
    let statement = statement.trim();
    let last = statement.lines().last().unwrap_or_default();
    let end = match last {
        "" => "",
        // Do not end a comment instead.
        last if last.contains("--") => "\n;",
        last if last.ends_with(';') => "",
        _ => ";",
    };
    format!("{statement}{end}")
}

/// `CREATE TABLE name (...)` with one column or constraint per line.
pub(crate) fn create_table(head: &str, parts: &[String]) -> String {
    if parts.is_empty() {
        return format!("{head} ()");
    }
    format!("{head} (\n    {}\n)", parts.join(",\n    "))
}

/// `(a, b)`
pub(crate) fn list(columns: &[String]) -> String {
    format!("({})", columns.join(", "))
}

pub(crate) fn foreign_key(
    columns: &[String],
    target: &str,
    references: &[String],
    on_update: &str,
    on_delete: &str,
) -> String {
    let mut sql = format!("FOREIGN KEY {} REFERENCES {target}", list(columns));
    // SQLite allows leaving out the target columns.
    if !references.is_empty() {
        sql = format!("{sql} {}", list(references));
    }
    for (event, rule) in [("UPDATE", on_update), ("DELETE", on_delete)] {
        if rule != "NO ACTION" {
            sql = format!("{sql} ON {event} {rule}");
        }
    }
    sql
}

/// When a trigger fires (`AFTER INSERT`), read from between its name and `ON`.
pub(crate) fn trigger_event(sql: &str, name: &str) -> String {
    let after = sql.split_once(name).map_or("", |(_, after)| after);
    after
        .trim_start_matches(['"', '`', ']', '\''])
        .split_whitespace()
        .take_while(|word| !word.eq_ignore_ascii_case("ON"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn missing(table: &TableRef) -> DbError {
    DbError::InvalidConfig(format!(
        "{} no longer exists. Refresh the tables.",
        table.display_name()
    ))
}

/// Joins the rows of a catalog query that returns one row per key column.
/// `rows` must be sorted by name.
pub(crate) fn group<T>(rows: Vec<(String, T)>) -> Vec<(String, Vec<T>)> {
    let mut groups: Vec<(String, Vec<T>)> = Vec::new();
    for (name, value) in rows {
        match groups.last_mut() {
            Some((last, values)) if *last == name => values.push(value),
            _ => groups.push((name, vec![value])),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_are_separated_and_ended_once() {
        let mut structure = Structure::default();
        for sql in ["CREATE TABLE t (id INT)\n", "", "CREATE INDEX i ON t (id);"] {
            structure.push_sql(sql);
        }
        assert_eq!(
            structure.sql,
            "CREATE TABLE t (id INT);\n\nCREATE INDEX i ON t (id);"
        );
        assert_eq!(
            create_table("CREATE TABLE t", &["a INT".into(), "b INT".into()]),
            "CREATE TABLE t (\n    a INT,\n    b INT\n)"
        );
    }

    #[test]
    fn details_name_the_columns_rules_and_events() {
        let names = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            foreign_key(
                &names(&["a", "b"]),
                "t",
                &names(&["x", "y"]),
                "NO ACTION",
                "CASCADE"
            ),
            "FOREIGN KEY (a, b) REFERENCES t (x, y) ON DELETE CASCADE"
        );
        assert_eq!(
            foreign_key(&names(&["a"]), "t", &[], "SET NULL", "NO ACTION"),
            "FOREIGN KEY (a) REFERENCES t ON UPDATE SET NULL"
        );
        assert_eq!(
            trigger_event(
                "CREATE TRIGGER \"log it\" after\n UPDATE OF a, b ON t BEGIN",
                "log it"
            ),
            "after UPDATE OF a, b"
        );
    }

    #[test]
    fn rows_with_the_same_name_form_one_group() {
        let rows = [("a", 1), ("a", 2), ("b", 3)].map(|(name, value)| (name.to_owned(), value));
        assert_eq!(
            group(rows.into()),
            [("a".to_owned(), vec![1, 2]), ("b".to_owned(), vec![3])]
        );
    }
}
