//! Copies tables from DuckDB to a server and back, and from the server's own types.
use castordb_core::engine::{self, EngineHandle, Event, Request};
use castordb_core::fake::{self, Maker};
use castordb_core::schema::compare::{compare, script, Difference};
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

    /// Everything at once, as the editor runs a script.
    async fn run_script(&mut self, script: &str) {
        let (pages, mut rows) = tokio::sync::mpsc::channel(1);
        let sql = script.to_owned();
        self.engine.send(Request::Stream { sql, pages }).expect("engine");
        while let Some(page) = rows.recv().await {
            page.unwrap_or_else(|error| panic!("{error}\n{script}"));
        }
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
    let parent = duck.tables(main)[1];
    let table = server.schema.tables[server.tables(into)[1]]
        .table
        .sql_name_for(server.kind);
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
        // The tables of other tests move the positions each time it reads them.
        let sides = [duck.side(parent, &[]), server.side(server.tables(into)[1], &[])];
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

/// Makes the tables of `target` like those of `source`, and then like those of
/// a DuckDB database. Both places must be empty of tables called `castor_sync_…`.
pub async fn match_structures(source: ConnectionConfig, target: ConnectionConfig) {
    let mut source = Database::connect(source).await;
    let mut target = Database::connect(target).await;
    let kind = target.kind;
    let clickhouse = kind == DriverKind::ClickHouse;
    let small = kind.is_sqlite() || kind == DriverKind::DuckDb;
    let engine = |sql: &str| match clickhouse {
        true => sql.replace(");;", ") ENGINE = MergeTree ORDER BY id;;"),
        false => sql.to_owned(),
    };
    let drop = "DROP TABLE IF EXISTS castor_sync_new;; DROP TABLE IF EXISTS castor_sync_changed;;
        DROP TABLE IF EXISTS castor_sync_old;; DROP TABLE IF EXISTS castor_sync_parent";
    let new = match kind {
        DriverKind::ClickHouse => {
            "CREATE TABLE castor_sync_parent (id Int32, name String);;
             CREATE TABLE castor_sync_new (id Int32, parent Nullable(Int32), total Decimal(10, 2) DEFAULT 5);;
             CREATE TABLE castor_sync_changed (id Int32, name String, parent Nullable(Int32), state String DEFAULT 'new');;"
        }
        _ => {
            "CREATE TABLE castor_sync_parent (id INTEGER NOT NULL, name VARCHAR(40) NOT NULL, PRIMARY KEY (id));;
             CREATE TABLE castor_sync_new (id INTEGER NOT NULL PRIMARY KEY, parent INTEGER, total DECIMAL(10, 2) DEFAULT 5,
               FOREIGN KEY (parent) REFERENCES castor_sync_parent (id));;
             CREATE INDEX castor_sync_total ON castor_sync_new (total);;
             CREATE TABLE castor_sync_changed (id INTEGER NOT NULL, name VARCHAR(80), parent INTEGER,
               state VARCHAR(9) DEFAULT 'new' NOT NULL, PRIMARY KEY (id));;"
        }
    };
    let old = match kind {
        DriverKind::ClickHouse => {
            "CREATE TABLE castor_sync_parent (id Int32, name String);;
             CREATE TABLE castor_sync_old (id Int32);;
             CREATE TABLE castor_sync_changed (id Int32, name Nullable(String), old Nullable(Int32));;"
        }
        _ if small => {
            "CREATE TABLE castor_sync_parent (id INTEGER NOT NULL, name VARCHAR(40) NOT NULL, PRIMARY KEY (id));;
             CREATE TABLE castor_sync_old (id INTEGER NOT NULL, PRIMARY KEY (id));;
             CREATE TABLE castor_sync_changed (id INTEGER NOT NULL, name VARCHAR(80), old INTEGER, PRIMARY KEY (id));;
             CREATE INDEX castor_sync_name ON castor_sync_changed (name);;"
        }
        _ => {
            "CREATE TABLE castor_sync_parent (id INTEGER NOT NULL, name VARCHAR(40) NOT NULL);;
             CREATE TABLE castor_sync_old (id INTEGER NOT NULL, PRIMARY KEY (id));;
             CREATE TABLE castor_sync_changed (id INTEGER NOT NULL, name VARCHAR(20) NOT NULL, old INTEGER, PRIMARY KEY (id),
               CONSTRAINT castor_sync_link FOREIGN KEY (old) REFERENCES castor_sync_old (id));;"
        }
    };
    let rows = "INSERT INTO castor_sync_parent (id, name) VALUES (1, 'one');;
        INSERT INTO castor_sync_old (id) VALUES (3);;
        INSERT INTO castor_sync_changed (id, name, old) VALUES (1, 'kept', 3)";
    source.run(drop).await;
    source.run(&engine(new)).await;
    if !small && !clickhouse {
        let link =
            "ALTER TABLE castor_sync_changed ADD CONSTRAINT castor_sync_parent_link FOREIGN KEY (parent)
            REFERENCES castor_sync_parent (id) ON DELETE CASCADE";
        source.run(link).await;
    }
    source.reload().await;
    let mut duck = Database::connect(duckdb()).await;
    duck.run(
        "CREATE TABLE castor_sync_parent (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL);;
         CREATE TABLE castor_sync_new (id BIGINT PRIMARY KEY, parent INTEGER REFERENCES castor_sync_parent (id), made TIMESTAMPTZ);;
         CREATE TABLE castor_sync_changed (id INTEGER PRIMARY KEY, name VARCHAR, price DECIMAL(9, 3), day DATE)",
    )
    .await;
    duck.reload().await;

    for source in [&source, &duck] {
        target.run(drop).await;
        target.run(&engine(old)).await;
        target.run(rows).await;
        target.reload().await;
        let text = match_script(source, &target).await;
        println!("{} to {kind}\n{text}", source.kind);
        assert!(
            text.contains("-- DROP TABLE") && text.contains("DROP COLUMN"),
            "{text}"
        );
        target.run_script(&text).await;
        target.reload().await;
        // What would lose rows waits for the user.
        let text = match_script(source, &target).await;
        assert!(text.contains("There is nothing to run"), "{text}");
        let lose = text.lines().filter_map(|line| line.strip_prefix("-- "));
        let lose: Vec<_> = lose
            .filter(|line| line.starts_with("ALTER") || line.starts_with("DROP"))
            .filter(|line| line.to_lowercase().contains("castor_sync_"))
            .collect();
        assert_eq!(lose.len(), 2, "{text}");
        if kind != DriverKind::DuckDb {
            target.run_script(&lose.join("\n")).await;
        } else {
            // DuckDB drops no column of a table with an index either.
            target.run("DROP INDEX castor_sync_name").await;
            target.run_script(&lose.join("\n")).await;
        }
        target.reload().await;
        if source.kind == kind || source.kind.is_sqlite() && kind.is_sqlite() {
            assert_eq!(left_over(source, &target), []);
        }
        let (pages, mut kept) = tokio::sync::mpsc::channel(1);
        let sql = "SELECT name FROM castor_sync_changed WHERE id = 1".to_owned();
        target
            .engine
            .send(Request::Stream { sql, pages })
            .expect("engine");
        let page = kept.recv().await.expect("page").expect("rows");
        assert_eq!(page, [[Value::Text("kept".into())]]);
    }
    target.run(drop).await;
    source.run(drop).await;
}

fn left_over(source: &Database, target: &Database) -> Vec<Difference> {
    let mut left = compare((&source.schema, source.kind), (&target.schema, target.kind));
    left.retain(|difference| difference.table.to_lowercase().contains("castor_sync_"));
    left
}

async fn match_script(source: &Database, target: &Database) -> String {
    let side = |side: &Database| script::Side {
        engine: side.engine.clone(),
        kind: side.kind,
        schema: side.schema.clone(),
    };
    script::script(&[side(source), side(target)], &AtomicU64::new(0))
        .await
        .expect("script")
}

/// The same for what only one engine has. `there` is what the target starts with.
#[allow(dead_code)] // Not every engine needs it.
pub async fn match_own(
    source: ConnectionConfig,
    target: ConnectionConfig,
    [new, there]: [&str; 2],
    hand: &[&str],
) {
    let mut source = Database::connect(source).await;
    let mut target = Database::connect(target).await;
    source.run(new).await;
    target.run(there).await;
    source.reload().await;
    target.reload().await;
    let text = match_script(&source, &target).await;
    println!("{text}");
    for note in hand {
        assert!(text.contains(note), "{note}\n{text}");
    }
    target.run_script(&text).await;
    target.reload().await;
    let text = match_script(&source, &target).await;
    if hand.is_empty() {
        assert!(text.contains("There is nothing to run"), "{text}");
        assert_eq!(left_over(&source, &target), []);
    }
}

/// Adds invented rows to two tables; the engine itself checks keys and types.
pub async fn invent(config: ConnectionConfig) {
    let mut database = Database::connect(config).await;
    let kind = database.kind;
    let (id, flag, moment, end) = match kind {
        DriverKind::Postgres => ("SERIAL", "BOOLEAN", "TIMESTAMPTZ", ""),
        DriverKind::MySql => ("INTEGER AUTO_INCREMENT", "BOOLEAN", "DATETIME", ""),
        DriverKind::SqlServer => ("INTEGER IDENTITY", "BIT", "DATETIME2", ""),
        DriverKind::Oracle => (
            "NUMBER(9) GENERATED ALWAYS AS IDENTITY",
            "NUMBER(1)",
            "TIMESTAMP",
            "",
        ),
        DriverKind::ClickHouse => (
            "INTEGER",
            "BOOLEAN",
            "DATETIME",
            " ENGINE = MergeTree ORDER BY id",
        ),
        _ => ("INTEGER", "BOOLEAN", "TIMESTAMP", ""),
    };
    let clickhouse = kind == DriverKind::ClickHouse;
    let keys = |text: &'static str| if clickhouse { "" } else { text };
    let people = format!(
        "CREATE TABLE castor_fake_people (id {id} NOT NULL, email VARCHAR(24) NOT NULL{}, first_name VARCHAR(5),
           country CHAR(2) NOT NULL, birth_date DATE, active {flag} NOT NULL, created_at {moment} NOT NULL,
           height DOUBLE PRECISION{}){end}",
        keys(" UNIQUE"),
        keys(", PRIMARY KEY (id)")
    );
    let orders = format!(
        "CREATE TABLE castor_fake_orders (id INTEGER NOT NULL, person_id INTEGER NOT NULL, total DECIMAL(6, 2) NOT NULL,
           quantity SMALLINT NOT NULL, status VARCHAR(20), notes VARCHAR(30){}){end}",
        keys(
            ", PRIMARY KEY (id), UNIQUE (person_id, quantity), \
             FOREIGN KEY (person_id) REFERENCES castor_fake_people (id)"
        )
    );
    // SQL Server and Oracle have their own words.
    let dialect = |sql: String| match kind {
        DriverKind::Oracle => sql
            .replace("INTEGER", "NUMBER(9)")
            .replace("SMALLINT", "NUMBER(4)"),
        _ => sql,
    };
    database.run(&dialect(people)).await;
    database.run(&dialect(orders)).await;

    if !clickhouse {
        let error = database.fill("castor_fake_orders", 10, |_| {}).await.unwrap_err();
        assert!(error.contains("has no rows to refer to"), "{error}");
    }
    let guessed = |plan: &mut fake::Plan| {
        let makers: Vec<_> = plan.fields.iter().map(|field| field.maker).collect();
        let automatic = !clickhouse && kind != DriverKind::DuckDb;
        let id = if automatic { Maker::Default } else { Maker::Counter };
        assert_eq!(makers[0], id);
        let first = [
            Maker::Email,
            Maker::FirstName,
            Maker::Country,
            Maker::BirthDate,
            Maker::Boolean,
        ];
        assert_eq!(makers[1..6], first);
        assert_eq!(makers[6..], [Maker::DateTime, Maker::Amount]);
        assert_eq!(plan.examples().len(), 8);
    };
    assert_eq!(database.fill("castor_fake_people", 1200, guessed).await, Ok(1200));
    assert_eq!(database.fill("castor_fake_people", 300, guessed).await, Ok(300));
    let count = "SELECT COUNT(*), COUNT(DISTINCT email), COUNT(DISTINCT id), MAX(id) FROM castor_fake_people";
    let found = database.numbers(count).await;
    assert_eq!((found[0], &found[2..]), (1500, &[1500, 1500][..]));
    // There, no column is unique.
    assert!(clickhouse || found[1] == 1500, "{found:?}");

    let check = |plan: &mut fake::Plan| {
        // An integer key of SQLite counts by itself.
        let id = if kind.is_sqlite() {
            Maker::Default
        } else {
            Maker::Counter
        };
        assert_eq!(plan.fields[0].maker, id);
        if !clickhouse {
            assert_eq!(plan.fields[1].maker, Maker::Reference);
        }
        assert_eq!(plan.fields[2].maker, Maker::Amount);
        assert_eq!(plan.fields[4].maker, Maker::Status);
        assert_eq!(plan.fields[5].maker, Maker::Sentence);
    };
    assert_eq!(database.fill("castor_fake_orders", 1000, check).await, Ok(1000));
    if !clickhouse {
        // The number of people and quantities sets the limit, and nothing stays behind.
        let few = |plan: &mut fake::Plan| plan.fields[3].maker = Maker::Rating;
        let error = database.fill("castor_fake_orders", 9000, few).await.unwrap_err();
        assert!(error.contains("not enough different values"), "{error}");
        let left = "SELECT COUNT(*), COUNT(DISTINCT id), MIN(id), MAX(id) FROM castor_fake_orders";
        assert_eq!(database.numbers(left).await, [1000, 1000, 1, 1000]);
    }
}

impl Database {
    async fn fill(&mut self, name: &str, rows: u64, change: impl Fn(&mut fake::Plan)) -> Result<u64, String> {
        let mut tables = self.schema.tables.iter();
        let entity = tables.find(|entity| entity.table.name.eq_ignore_ascii_case(name));
        let table = entity.expect("table").table.clone();
        let request = Request::LoadStructure {
            id: 8,
            table: table.clone(),
        };
        self.engine.send(request).expect("engine");
        let structure = loop {
            if let Event::StructureLoaded { id: 8, result } = self.events.recv().await.expect("event") {
                break result.expect("structure");
            }
        };
        let mut plan = fake::Plan::new(self.kind, &table, &self.schema, &structure).expect("plan");
        change(&mut plan);
        let plan = Arc::new(plan);
        self.engine
            .send(Request::Fill { id: 9, plan, rows })
            .expect("engine");
        loop {
            if let Event::Fill { id: 9, status } = self.events.recv().await.expect("event") {
                match status {
                    fake::Status::Running(_) => {}
                    fake::Status::Done(rows) => return Ok(rows),
                    fake::Status::Cancelled => return Err("cancelled".into()),
                    fake::Status::Failed(error) => return Err(error),
                }
            }
        }
    }

    async fn numbers(&self, sql: &str) -> Vec<u64> {
        let (pages, mut rows) = tokio::sync::mpsc::channel(1);
        let sql = sql.to_owned();
        self.engine.send(Request::Stream { sql, pages }).expect("engine");
        let mut out = Vec::new();
        while let Some(page) = rows.recv().await {
            out.extend(page.expect("rows").into_iter().flatten());
        }
        out.iter()
            .map(|value| value.to_text().parse().expect("number"))
            .collect()
    }
}
