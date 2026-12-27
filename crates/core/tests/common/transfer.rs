//! Copies tables from DuckDB to a server and back, and from the server's own types.
use castordb_core::engine::{self, EngineHandle, Event, Request};
use castordb_core::schema::Schema;
use castordb_core::transfer::{self, Outcome, Status};
use castordb_core::{diff, sync, ConnectionConfig, DriverKind, Value};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedReceiver;

struct Database {
    engine: EngineHandle,
    events: UnboundedReceiver<Event>,
    kind: DriverKind,
    schema: Arc<Schema>,
}

impl Database {
    async fn connect(config: ConnectionConfig) -> Self {
        let kind = config.kind();
        let (engine, mut events) = engine::spawn(100);
        engine.send(Request::Connect(config)).expect("engine");
        loop {
            match events.recv().await.expect("event") {
                Event::Connected { .. } => break,
                Event::ConnectFailed(error) => panic!("{error}"),
                _ => {}
            }
        }
        let schema = Arc::default();
        let mut database = Self {
            engine,
            events,
            kind,
            schema,
        };
        database.reload().await;
        database
    }

    async fn reload(&mut self) {
        self.engine.send(Request::LoadSchema { id: 1 }).expect("engine");
        self.schema = loop {
            if let Event::SchemaLoaded { result, .. } = self.events.recv().await.expect("event") {
                break result.expect("schema");
            }
        };
    }

    async fn run(&mut self, script: &str) {
        for sql in script.split(";;").filter(|sql| !sql.trim().is_empty()) {
            let (pages, mut rows) = tokio::sync::mpsc::channel(1);
            let sql = sql.to_owned();
            let request = Request::Stream {
                sql: sql.clone(),
                pages,
            };
            self.engine.send(request).expect("engine");
            while let Some(page) = rows.recv().await {
                page.unwrap_or_else(|error| panic!("{error}\n{sql}"));
            }
        }
        self.reload().await;
    }

    /// The tables of these tests in the schema `within`, by name.
    fn tables(&self, within: Option<&str>) -> Vec<usize> {
        let mut found: Vec<_> = (0..self.schema.tables.len())
            .filter(|&at| {
                let table = &self.schema.tables[at].table;
                table.schema.as_deref() == within && table.name.to_lowercase().starts_with("castor_copy_")
            })
            .collect();
        found.sort_by_key(|&at| self.schema.tables[at].table.name.to_lowercase());
        found
    }

    fn side(&self, at: usize, skip: &[&str]) -> diff::Side {
        let entity = &self.schema.tables[at];
        let mut columns = entity.columns.clone();
        columns.retain(|column| !skip.contains(&column.name.to_lowercase().as_str()));
        diff::Side {
            engine: self.engine.clone(),
            kind: self.kind,
            table: entity.table.clone(),
            columns,
        }
    }

    async fn copy_to(
        &self,
        tables: &[usize],
        other: &mut Self,
        into: Option<&str>,
    ) -> (Outcome, Vec<String>) {
        let [from, to] = [self, &*other].map(|side| (side.schema.as_ref(), side.kind));
        let plan = transfer::plan(from, to, into, tables).expect("plan");
        let notes = plan.notes.clone();
        let request = Request::Copy {
            id: 7,
            source: self.engine.clone(),
            plan: Arc::new(plan),
        };
        other.engine.send(request).expect("engine");
        let outcome = loop {
            let event = other.events.recv().await.expect("event");
            if let Event::Copy {
                id: 7,
                status: Status::Done(outcome),
            } = event
            {
                break outcome;
            }
        };
        other.reload().await;
        (outcome.as_ref().clone(), notes)
    }
}

/// Every table of one side must have the same rows as its copy.
async fn same_rows(a: (&Database, Option<&str>), b: (&Database, Option<&str>), skip: &[&str]) {
    let tables = [a, b].map(|(side, within)| side.tables(within));
    assert_eq!(tables[0].len(), tables[1].len());
    for pair in tables[0].iter().zip(&tables[1]) {
        let sides = [a.0.side(*pair.0, skip), b.0.side(*pair.1, skip)];
        let report = diff::compare(&sides, &[0], &AtomicU64::new(0))
            .await
            .expect("compare");
        assert!(report.equal > 0);
        let first = report.differences.first().map(|d| {
            let value = |row: &Option<Vec<Value>>, at: usize| {
                row.as_ref().map(|row| row[at].preview(60).into_owned())
            };
            let changed = d.changed.iter().map(|&at| {
                let column = &sides[0].columns[at];
                (column.name.clone(), value(&d.before, at), value(&d.after, at))
            });
            (
                value(&d.before, 0),
                value(&d.after, 0),
                changed.collect::<Vec<_>>(),
            )
        });
        assert_eq!(
            (report.changed, report.only),
            (0, [0, 0]),
            "{:?} {first:?}",
            sides[1].kind
        );
    }
}

fn duckdb() -> ConnectionConfig {
    ConnectionConfig::DuckDb {
        path: ":memory:".into(),
    }
}

/// Changes the rows of a copy and makes it equal again with a script.
async fn make_equal(duck: &Database, server: &mut Database, into: Option<&str>) {
    let main = Some("main");
    let parents = [duck.tables(main)[1], server.tables(into)[1]];
    let table = server.schema.tables[parents[1]].table.sql_name_for(server.kind);
    let clickhouse = server.kind == DriverKind::ClickHouse;
    for key in [0, 1] {
        let changes = if clickhouse {
            "ALTER TABLE castor_copy_parent DELETE WHERE id BETWEEN 100 AND 1300 SETTINGS mutations_sync = 1"
        } else {
            "DELETE FROM castor_copy_parent WHERE id BETWEEN 100 AND 1300;;
             DELETE FROM castor_copy_parent WHERE id = -1;;
             UPDATE castor_copy_parent SET price = 0, active = NULL, born = NULL, happened = NULL, moment = NULL, clock = NULL,
               ratio = NULL, big = 0, code = NULL, doc = NULL, tags = NULL WHERE id BETWEEN 11 AND 50;;
             INSERT INTO castor_copy_parent (id, name) VALUES (9001, 'it''s \\ extra');;
             INSERT INTO castor_copy_parent (id, name) VALUES (9002, 'more')"
        };
        server.run(&changes.replace("castor_copy_parent", &table)).await;
        let sides = [duck.side(parents[0], &[]), server.side(parents[1], &[])];
        let read = AtomicU64::new(0);
        let script = |delete| {
            let changes = sync::Changes {
                insert: true,
                update: delete,
                delete,
            };
            sync::script(&sides, std::slice::from_ref(&key), changes, &read)
        };
        if clickhouse {
            assert!(script(true).await.is_err());
        }
        if key == 1 && server.kind == DriverKind::Oracle {
            // The names are large objects, which Oracle cannot look for.
            assert!(script(true).await.is_err());
            server.run(&format!("DELETE FROM {table} WHERE id > 9000")).await;
            break;
        }
        let script = script(!clickhouse).await.expect("script");
        let expected = if clickhouse {
            "0 to remove, 0 to change, 1201 to add"
        } else {
            "2 to remove, 40 to change, 1202 to add"
        };
        assert!(script.contains(expected), "{}", &script[..200]);
        server.run(&script).await;
        same_rows((duck, main), (server, into), &[]).await;
    }
}

/// `drop` removes the tables `castor_copy_a_child`, `castor_copy_parent` and
/// `castor_copy_own`, if they are there, and `own` creates the last one with
/// the types that only this server has. Its first column is a number. `other`
/// is an empty place on the same server, with a script that empties it.
pub async fn exercise(
    config: ConnectionConfig,
    into: Option<&str>,
    [drop, own]: [&str; 2],
    other: Option<(ConnectionConfig, Option<&str>, &str)>,
) {
    const ROWS: u64 = 2_345;
    let mut server = Database::connect(config).await;
    server.run(drop).await;
    let kind = server.kind;
    let mut duck = Database::connect(duckdb()).await;
    duck.run(&format!(
        "CREATE TABLE castor_copy_parent (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL, price DECIMAL(12, 2),
           active BOOLEAN, born DATE, happened TIMESTAMP, moment TIMESTAMPTZ, clock TIME, ratio DOUBLE,
           big BIGINT, code UUID, raw BLOB, doc JSON, tags INTEGER[]);;
         CREATE TABLE castor_copy_a_child (id BIGINT PRIMARY KEY, parent INTEGER REFERENCES castor_copy_parent (id),
           note VARCHAR);;
         INSERT INTO castor_copy_parent
           SELECT i, 'ñ € 😀 \"x\" \\ ''' || i || chr(10) || chr(9) || 'z', i * 1.01, i % 2 = 0, DATE '1950-01-01' + i::INTEGER,
                  TIMESTAMP '2026-01-02 03:04:05.25' + INTERVAL (i) HOUR,
                  ('2026-01-02 03:04:05.' || i || '+02')::TIMESTAMPTZ,
                  TIME '01:02:03', i / 7.0, 9000000000000000000 + i, uuid(), '\\x00\\xFF''\\x0A'::BLOB,
                  '{{\"a\": 1}}', [i, i + 1]
           FROM range(1, {ROWS} - 1) t(i);;
         INSERT INTO castor_copy_parent (id, name) VALUES (0, 'only nulls'), (-1, repeat('long ', 9000));;
         INSERT INTO castor_copy_a_child SELECT i, i, 'note ' || i FROM range(1, 11) t(i);;
         INSERT INTO castor_copy_a_child VALUES (11, NULL, NULL)"
    ))
    .await;

    let main = Some("main");
    let (outcome, notes) = duck.copy_to(&duck.tables(main), &mut server, into).await;
    assert_eq!(outcome.failed, [""; 0]);
    assert_eq!((outcome.tables, outcome.rows), (2, ROWS + 11));
    same_rows((&duck, main), (&server, into), &[]).await;
    let links = |side: &Database, within| {
        let tables = side.tables(within);
        let links = side.schema.links.iter();
        links.filter(|link| tables.contains(&link.from.table)).count()
    };
    if kind == DriverKind::ClickHouse {
        assert!(notes[0].contains("ClickHouse has none"), "{notes:?}");
    } else {
        assert_eq!(links(&server, into), 1);
        // The same rows again: the keys refuse them, and the tables stay as they were.
        let (outcome, _) = duck.copy_to(&duck.tables(main), &mut server, into).await;
        assert_eq!((outcome.tables, outcome.failed.len()), (0, 2), "{outcome:?}");
        same_rows((&duck, main), (&server, into), &[]).await;
    }

    make_equal(&duck, &mut server, into).await;

    // Back again, which reads the types that the copy gave to the columns.
    let mut back = Database::connect(duckdb()).await;
    let (outcome, _) = server.copy_to(&server.tables(into), &mut back, main).await;
    assert_eq!(outcome.failed, [""; 0]);
    // ClickHouse does not tell bytes from text.
    let skip: &[&str] = if kind == DriverKind::ClickHouse {
        &["raw"]
    } else {
        &[]
    };
    same_rows((&server, into), (&back, main), skip).await;
    assert_eq!(links(&back, main), usize::from(kind != DriverKind::ClickHouse));

    // The types of the server, to another engine and to itself.
    server.run(drop).await;
    server.run(own).await;
    let mut back = Database::connect(duckdb()).await;
    let (outcome, _) = server.copy_to(&server.tables(into), &mut back, main).await;
    assert_eq!((outcome.failed.as_slice(), outcome.tables), (&[][..], 1));
    same_rows((&server, into), (&back, main), &[]).await;
    let Some((config, into_other, clean)) = other else {
        return;
    };
    let mut twin = Database::connect(config).await;
    twin.run(clean).await;
    let (outcome, _) = server.copy_to(&server.tables(into), &mut twin, into_other).await;
    assert_eq!((outcome.failed.as_slice(), outcome.tables), (&[][..], 1));
    same_rows((&server, into), (&twin, into_other), &[]).await;
    let types = |side: &Database, within| -> Vec<String> {
        let columns = side.schema.tables[side.tables(within)[0]].columns.iter();
        columns.map(|column| column.data_type.clone()).collect()
    };
    assert_eq!(types(&server, into), types(&twin, into_other));
}
