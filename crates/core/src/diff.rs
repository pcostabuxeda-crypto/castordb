//! Compares the rows of two tables, which can live in different databases.
//!
//! Both tables are read once at the same time. Rows pair up by key, in any
//! order, and only a hash of each unpaired row stays in memory. A second read
//! fetches the values of the first differences.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::mpsc;

use crate::engine::{EngineHandle, Request};
use crate::{ColumnInfo, DbError, DriverKind, Row, TableRef, Value};

/// Rows of each kind that [`Report::differences`] holds at most.
pub const SHOWN: usize = 500;
/// Rows without a partner to remember per table, about 300 MB.
const MAX_UNPAIRED: usize = 10_000_000;

/// One of the two tables. Both list the columns to compare in the same order.
#[derive(Debug, Clone)]
pub struct Side {
    pub engine: EngineHandle,
    pub kind: DriverKind,
    pub table: TableRef,
    pub columns: Vec<ColumnInfo>,
}

impl Side {
    fn read(&self) -> Result<mpsc::Receiver<Result<Vec<Row>, DbError>>, DbError> {
        let names: Vec<_> = self.columns.iter().map(|c| self.kind.quote(&c.name)).collect();
        let sql = format!(
            "SELECT {} FROM {}",
            names.join(", "),
            self.table.sql_name_for(self.kind)
        );
        let (pages, rows) = mpsc::channel(2);
        self.engine
            .send(Request::Stream { sql, pages })
            .map_err(|_| DbError::NotConnected)?;
        Ok(rows)
    }
}

/// A row that is not the same in both tables.
#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    /// `None` when the row is only in the second table.
    pub before: Option<Row>,
    /// `None` when the row is only in the first table.
    pub after: Option<Row>,
    /// The columns that changed, when the row is in both.
    pub changed: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub equal: u64,
    pub changed: u64,
    /// Rows only in the first table, and only in the second.
    pub only: [u64; 2],
    /// Changed rows, then those only in the first table, then the second.
    pub differences: Vec<Difference>,
}

/// Compares two tables whose rows pair up by the columns in `key`. `read`
/// counts the rows as they arrive. Dropping the future stops both queries.
pub async fn compare(sides: &[Side; 2], key: &[usize], read: &AtomicU64) -> Result<Report, DbError> {
    compare_within(sides, key, read, MAX_UNPAIRED, |_| Ok(SHOWN)).await
}

/// Like [`compare`], but `limit` sees the counts and says how many differences
/// of each kind to read.
pub(crate) async fn compare_all(
    sides: &[Side; 2],
    key: &[usize],
    read: &AtomicU64,
    limit: impl FnOnce(&Report) -> Result<usize, DbError>,
) -> Result<Report, DbError> {
    compare_within(sides, key, read, MAX_UNPAIRED, limit).await
}

async fn compare_within(
    sides: &[Side; 2],
    key: &[usize],
    read: &AtomicU64,
    max_unpaired: usize,
    limit: impl FnOnce(&Report) -> Result<usize, DbError>,
) -> Result<Report, DbError> {
    let columns = sides[0].columns.len();
    if key.is_empty() || columns != sides[1].columns.len() || key.iter().any(|&at| at >= columns) {
        return Err(DbError::Edit("Choose the columns that identify a row."));
    }
    let families: Vec<_> = sides[0]
        .columns
        .iter()
        .zip(&sides[1].columns)
        .map(|(a, b)| Family::of(&a.data_type).with(Family::of(&b.data_type)))
        .collect();
    let all: Vec<_> = (0..columns).collect();

    let mut report = Report::default();
    let mut unpaired = [HashMap::new(), HashMap::new()];
    let mut changed = Vec::new();
    let [mut left, mut right] = [sides[0].read()?, sides[1].read()?];
    loop {
        // One page from each at a time, so tables in the same order pair up at once.
        let pages = tokio::join!(left.recv(), right.recv());
        if matches!(pages, (None, None)) {
            break;
        }
        for (side, page) in [pages.0, pages.1].into_iter().enumerate() {
            let rows = page.transpose()?.unwrap_or_default();
            read.fetch_add(rows.len() as u64, Ordering::Relaxed);
            for row in &rows {
                let id = hash(row, key, &families);
                let content = hash(row, &all, &families);
                match unpaired[1 - side].remove(&id) {
                    Some(other) if other == content => report.equal += 1,
                    Some(_) => {
                        report.changed += 1;
                        if changed.len() < crate::sync::MAX_ROWS {
                            changed.push(id);
                        }
                    }
                    None if unpaired[side].insert(id, content).is_some() => {
                        return Err(repeated(&sides[side], key));
                    }
                    None if unpaired[side].len() > max_unpaired => {
                        return Err(DbError::InvalidConfig(format!(
                            "More than {max_unpaired} rows of {} have no partner yet. Compare a smaller table.",
                            sides[side].table.display_name()
                        )));
                    }
                    None => {}
                }
            }
        }
    }
    report.only = [unpaired[0].len() as u64, unpaired[1].len() as u64];

    let limit = limit(&report)?;
    let changed: HashSet<u64> = changed.into_iter().take(limit).collect();
    let (before, after) = tokio::try_join!(
        fetch(&sides[0], key, &families, &changed, &unpaired[0], limit),
        fetch(&sides[1], key, &families, &changed, &unpaired[1], limit),
    )?;
    let mut after_changed: HashMap<_, _> = after.changed.into_iter().collect();
    for (id, before) in before.changed {
        let Some(after) = after_changed.remove(&id) else {
            continue;
        };
        let columns: Vec<_> = (0..columns)
            .filter(|&at| canonical(&before[at], families[at]) != canonical(&after[at], families[at]))
            .collect();
        // Empty when somebody changed the row between the two reads.
        if !columns.is_empty() {
            report.differences.push(Difference {
                before: Some(before),
                after: Some(after),
                changed: columns,
            });
        }
    }
    let only = |before, after| Difference {
        before,
        after,
        changed: Vec::new(),
    };
    let removed = before.only.into_iter().map(|row| only(Some(row), None));
    let added = after.only.into_iter().map(|row| only(None, Some(row)));
    report.differences.extend(removed.chain(added));
    Ok(report)
}

fn repeated(side: &Side, key: &[usize]) -> DbError {
    let names: Vec<_> = key.iter().map(|&at| side.columns[at].name.as_str()).collect();
    DbError::InvalidConfig(format!(
        "Several rows of {} have the same {}. Choose more columns, until they identify one row.",
        side.table.display_name(),
        names.join(", ")
    ))
}

#[derive(Default)]
struct Found {
    changed: Vec<(u64, Row)>,
    only: Vec<Row>,
}

/// Reads the table again, up to the last row that will be shown.
async fn fetch(
    side: &Side,
    key: &[usize],
    families: &[Family],
    changed: &HashSet<u64>,
    only: &HashMap<u64, u64>,
    limit: usize,
) -> Result<Found, DbError> {
    let mut found = Found::default();
    let missing =
        |found: &Found| found.changed.len() < changed.len() || found.only.len() < only.len().min(limit);
    if !missing(&found) {
        return Ok(found);
    }
    let mut seen = HashSet::new();
    let mut pages = side.read()?;
    while let Some(page) = pages.recv().await {
        for row in page? {
            let id = hash(&row, key, families);
            let listed = changed.contains(&id) || only.contains_key(&id);
            // The first read misses a repeated key when one of its rows had a partner.
            if listed && !seen.insert(id) {
                return Err(repeated(side, key));
            }
            if changed.contains(&id) {
                found.changed.push((id, row));
            } else if found.only.len() < limit && only.contains_key(&id) {
                found.only.push(row);
            }
        }
        if !missing(&found) {
            break;
        }
    }
    Ok(found)
}

// shortcut: 64 bits, so two of ten million rows collide once in 300,000
// comparisons. Use 128 if much larger tables can be compared one day.
fn hash(row: &Row, columns: &[usize], families: &[Family]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for &at in columns {
        canonical(&row[at], families[at]).hash(&mut hasher);
    }
    hasher.finish()
}

/// How to read the text of a column, so that engines which write the same
/// value in different ways still agree: `1.50` and `1.5`, or `true` and `1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Number,
    Time,
    Uuid,
    Other,
}

impl Family {
    fn of(data_type: &str) -> Self {
        let name = data_type.to_ascii_lowercase();
        let name = name
            .trim_start_matches("nullable(")
            .trim_start_matches("lowcardinality(");
        if name.ends_with("[]") || name.starts_with("interval") {
            return Self::Other;
        }
        if name.starts_with("binary_") {
            // Oracle's BINARY_FLOAT and BINARY_DOUBLE.
            return Self::Number;
        }
        let word: String = name.chars().take_while(char::is_ascii_alphabetic).collect();
        match word.as_str() {
            "int" | "uint" | "tinyint" | "utinyint" | "smallint" | "usmallint" | "mediumint" | "integer"
            | "uinteger" | "bigint" | "ubigint" | "hugeint" | "uhugeint" | "serial" | "bigserial"
            | "decimal" | "numeric" | "number" | "real" | "double" | "float" | "money" | "smallmoney"
            | "bool" | "boolean" | "bit" | "year" => Self::Number,
            "date" | "time" | "timetz" | "datetime" | "datetimeoffset" | "smalldatetime" | "timestamp"
            | "timestamptz" => Self::Time,
            "uuid" | "uniqueidentifier" => Self::Uuid,
            _ => Self::Other,
        }
    }

    /// A number kept as text on the other side is still a number.
    fn with(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (a, Self::Other) => a,
            (Self::Other, b) => b,
            _ => Self::Other,
        }
    }
}

/// The value as comparable text, or `None` for NULL.
fn canonical(value: &Value, family: Family) -> Option<Cow<'_, str>> {
    let text = match value {
        Value::Null => return None,
        Value::Bool(flag) if family == Family::Number => Cow::Borrowed(if *flag { "1" } else { "0" }),
        value => value.to_text(),
    };
    Some(match family {
        Family::Number => number(&text).map_or(text, Cow::Owned),
        Family::Time => {
            // Not every engine keeps the zone of a moment, so all of them go to UTC.
            let zone = text.get(10..).is_some_and(|rest| rest.contains(['Z', '+', '-']));
            let utc = zone.then(|| crate::convert::moment(&text, false)).flatten();
            Cow::Owned(time(utc.as_deref().unwrap_or(&text)))
        }
        Family::Uuid => Cow::Owned(text.to_ascii_lowercase()),
        Family::Other => text,
    })
}

/// Drops the zeros that do not change a decimal number.
fn number(text: &str) -> Option<String> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let plain = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || !plain(whole) || !plain(fraction) {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    let mut out = String::new();
    if digits.len() < text.len() && !(whole.is_empty() && fraction.is_empty()) {
        out.push('-');
    }
    out.push_str(if whole.is_empty() { "0" } else { whole });
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    Some(out)
}

/// `2026-01-02T03:04:05.600` and `2026-01-02 03:04:05.6` are the same time, and
/// `2026-01-02 00:00:00` is the day alone, as Oracle writes every DATE.
fn time(text: &str) -> String {
    let text = text.replacen('T', " ", 1);
    let Some((start, rest)) = text.split_once('.') else {
        return match text.strip_suffix(" 00:00:00") {
            Some(day) => day.to_owned(),
            None => text,
        };
    };
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let (fraction, zone) = rest.split_at(end);
    match fraction.trim_end_matches('0') {
        "" => time(&format!("{start}{zone}")),
        fraction => format!("{start}.{fraction}{zone}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine;

    #[test]
    fn engines_agree_on_the_same_value() {
        let same = |a: Value, b: Value, family| {
            assert_eq!(canonical(&a, family), canonical(&b, family), "{a:?} {b:?}");
        };
        let text = |text: &str| Value::Text(text.into());
        same(text("1.50"), Value::Float(1.5), Family::Number);
        same(Value::Int(1), Value::Bool(true), Family::Number);
        same(text("-0.00"), Value::Int(0), Family::Number);
        same(text("007"), Value::Int(7), Family::Number);
        same(text("NaN"), Value::Float(f64::NAN), Family::Number);
        same(
            text("2026-01-02T03:04:05.600"),
            text("2026-01-02 03:04:05.6"),
            Family::Time,
        );
        for moment in [
            "2026-01-02 01:04:05.1+00",
            "2026-01-02 03:04:05.1000 +02:00",
            "2026-01-02 01:04:05.1",
        ] {
            same(text("2026-01-02T01:04:05.100Z"), text(moment), Family::Time);
        }
        same(text("03:04:05.000+02"), text("03:04:05+02"), Family::Time);
        same(text("2026-01-02 00:00:00.000"), text("2026-01-02"), Family::Time);
        same(text("AB-1"), text("ab-1"), Family::Uuid);
        assert_ne!(
            canonical(&text("1.50"), Family::Other),
            canonical(&text("1.5"), Family::Other)
        );
        assert_ne!(
            canonical(&Value::Null, Family::Other),
            canonical(&text(""), Family::Other)
        );
        assert_eq!(Family::of("Nullable(Decimal(9, 2))"), Family::Number);
        assert_eq!(Family::of("timestamp without time zone"), Family::Time);
        assert_eq!(Family::of("integer[]"), Family::Other);
        assert_eq!(Family::of("BINARY_DOUBLE"), Family::Number);
        assert_eq!(
            Family::of("numeric").with(Family::of("varchar(9)")),
            Family::Number
        );
    }

    async fn side(dir: &std::path::Path, name: &str, sql: &str) -> Side {
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap();
        let (engine, mut events) = engine::spawn(100);
        engine
            .send(Request::Connect(crate::ConnectionConfig::Sqlite { path }))
            .unwrap();
        while !matches!(events.recv().await.unwrap(), engine::Event::Connected { .. }) {}
        let (pages, mut rows) = mpsc::channel(1);
        engine
            .send(Request::Stream {
                sql: sql.into(),
                pages,
            })
            .unwrap();
        while let Some(page) = rows.recv().await {
            page.unwrap();
        }
        Side {
            engine,
            kind: DriverKind::Sqlite,
            table: TableRef {
                schema: None,
                name: "t".into(),
            },
            columns: ["id", "name"]
                .map(|name| ColumnInfo {
                    name: name.into(),
                    data_type: String::new(),
                    nullable: true,
                    primary_key: name == "id",
                })
                .into(),
        }
    }

    const ROWS: &str = "CREATE TABLE t(id, name);
        INSERT INTO t WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5000)
        SELECT n, 'row ' || n FROM r";

    #[tokio::test]
    async fn finds_every_difference_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let left = side(dir.path(), "a.db", &format!("{ROWS} ORDER BY n")).await;
        let right = side(
            dir.path(),
            "b.db",
            &format!(
                "{ROWS} ORDER BY n DESC; DELETE FROM t WHERE id = 7; UPDATE t SET name = NULL WHERE id = 3000;
                 UPDATE t SET name = 'other' WHERE id = 9; INSERT INTO t VALUES (9001, 'new'), (9002, NULL)"
            ),
        )
        .await;
        let read = AtomicU64::new(0);
        let report = compare(&[left.clone(), right.clone()], &[0], &read)
            .await
            .unwrap();
        assert_eq!(read.load(Ordering::Relaxed), 5_000 + 5_001);
        assert_eq!(
            (report.equal, report.changed, report.only),
            (4_997, 2, [1, 2]),
            "{report:?}"
        );
        let text = |text: &str| Value::Text(text.into());
        assert_eq!(
            report.differences,
            [
                Difference {
                    before: Some(vec![Value::Int(9), text("row 9")]),
                    after: Some(vec![Value::Int(9), text("other")]),
                    changed: vec![1],
                },
                Difference {
                    before: Some(vec![Value::Int(3000), text("row 3000")]),
                    after: Some(vec![Value::Int(3000), Value::Null]),
                    changed: vec![1],
                },
                Difference {
                    before: Some(vec![Value::Int(7), text("row 7")]),
                    after: None,
                    changed: vec![],
                },
                Difference {
                    before: None,
                    after: Some(vec![Value::Int(9001), text("new")]),
                    changed: vec![],
                },
                Difference {
                    before: None,
                    after: Some(vec![Value::Int(9002), Value::Null]),
                    changed: vec![],
                },
            ]
        );

        // Opposite orders leave many rows waiting for their partner.
        let sides = [left, right];
        let error = compare_within(&sides, &[0], &read, 1_000, |_| Ok(SHOWN))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no partner"), "{error}");
        assert!(compare(&sides, &[], &read).await.is_err());
    }

    #[tokio::test]
    async fn long_lists_are_cut_but_counted_and_repeated_keys_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let left = side(dir.path(), "a.db", ROWS).await;
        let empty = side(dir.path(), "b.db", "CREATE TABLE t(id, name)").await;
        let read = AtomicU64::new(0);
        let report = compare(&[left.clone(), empty], &[0], &read).await.unwrap();
        assert_eq!(report.only, [5_000, 0]);
        assert_eq!(report.differences.len(), SHOWN);

        let twice = side(
            dir.path(),
            "c.db",
            "CREATE TABLE t(id, name); INSERT INTO t VALUES (-1, 'a'), (-1, 'b')",
        )
        .await;
        let sides = [left, twice];
        let error = compare(&sides, &[0], &read).await.unwrap_err();
        assert!(error.to_string().contains("the same id"), "{error}");
        assert!(compare(&sides, &[0, 1], &read).await.is_ok());

        let paired = side(
            dir.path(),
            "d.db",
            "CREATE TABLE t(id, name); INSERT INTO t VALUES (1, 'row 1'), (1, 'b')",
        )
        .await;
        let error = compare(&[sides[0].clone(), paired], &[0], &read)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("the same id"), "{error}");

        let mut wrong = sides.clone();
        wrong[1].table.name = "nothing".into();
        let error = compare(&wrong, &[0], &read).await.unwrap_err();
        assert!(error.to_string().contains("nothing"), "{error}");
    }
}
