//! The same transaction checks for every engine, through the engine's channels.

use std::sync::Arc;
use std::time::Duration;

use castordb_core::edits::{Change, EditPlan, Fields};
use castordb_core::engine::{self, EngineHandle, Event, QueryId, Request};
use castordb_core::transaction::Status;
use castordb_core::{ColumnInfo, ConnectionConfig, DriverKind, Page, TableRef, Value};
use tokio::sync::mpsc::UnboundedReceiver;

const TABLE: &str = "tx_people";

struct Client {
    engine: EngineHandle,
    events: UnboundedReceiver<Event>,
    /// Those that nobody has asked for yet.
    skipped: Vec<Event>,
    kind: DriverKind,
    last: QueryId,
}

impl Client {
    async fn open(config: &ConnectionConfig) -> Self {
        let (engine, events) = engine::spawn(2);
        let mut client = Self {
            engine,
            events,
            skipped: Vec::new(),
            kind: config.kind(),
            last: 0,
        };
        client.send(Request::Connect(config.clone()));
        client
            .find(|event| match event {
                Event::Connected { .. } => Some(()),
                Event::ConnectFailed(error) => panic!("{error}"),
                _ => None,
            })
            .await;
        client
    }

    fn send(&self, request: Request) {
        self.engine.send(request).expect("engine");
    }

    /// The first event for which `pick` returns something, new or skipped.
    async fn find<T>(&mut self, pick: impl Fn(Event) -> Option<T>) -> T {
        for index in 0..self.skipped.len() {
            if let Some(value) = pick(self.skipped[index].clone()) {
                self.skipped.remove(index);
                return value;
            }
        }
        let found = async {
            loop {
                let event = self.events.recv().await.expect("engine");
                match pick(event.clone()) {
                    Some(value) => return value,
                    None => self.skipped.push(event),
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), found)
            .await
            .unwrap_or_else(|_| panic!("no answer after query {}", self.last))
    }

    fn start(&mut self, sql: impl Into<String>) -> QueryId {
        self.last += 1;
        self.send(Request::Execute {
            id: self.last,
            sql: sql.into(),
        });
        self.last
    }

    async fn answer(&mut self, query: QueryId) -> Result<Arc<Page>, String> {
        self.find(|event| match event {
            Event::Page { id, page } if id == query => Some(Ok(page)),
            Event::QueryFailed { id, error } if id == query => Some(Err(error)),
            _ => None,
        })
        .await
    }

    async fn run(&mut self, sql: impl Into<String>) -> Result<Arc<Page>, String> {
        let query = self.start(sql);
        self.answer(query).await
    }

    async fn status(&mut self) -> Status {
        self.find(|event| match event {
            Event::Transaction(status) => Some(status),
            _ => None,
        })
        .await
    }

    async fn ask(&mut self, request: Request) -> Status {
        self.send(request);
        self.status().await
    }

    async fn ids(&mut self) -> Vec<i64> {
        // One row, so that the result is never left open.
        let sql = match self.kind {
            DriverKind::Oracle => {
                format!("SELECT LISTAGG(id, ',') WITHIN GROUP (ORDER BY id) FROM {TABLE}")
            }
            DriverKind::SqlServer => {
                format!(
                    "SELECT STRING_AGG(CAST(id AS varchar(9)), ',') WITHIN GROUP (ORDER BY id) FROM {TABLE}"
                )
            }
            DriverKind::MySql => format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM {TABLE}"),
            DriverKind::Sqlite => {
                format!("SELECT group_concat(id) FROM (SELECT id FROM {TABLE} ORDER BY id)")
            }
            _ => format!("SELECT string_agg(CAST(id AS varchar), ',' ORDER BY id) FROM {TABLE}"),
        };
        let page = self.run(sql).await.expect("ids");
        match &page.rows[0][0] {
            Value::Text(ids) => ids.split(',').map(|id| id.parse().expect("id")).collect(),
            other => panic!("{other:?}"),
        }
    }
}

fn insert(id: i64) -> String {
    format!("INSERT INTO {TABLE} (id, name) VALUES ({id}, 'person {id}')")
}

/// Needs a database where `tx_people` does not exist.
pub async fn exercise(config: ConnectionConfig) {
    let mut db = Client::open(&config).await;
    let kind = db.kind;
    let restarts = matches!(kind, DriverKind::MySql | DriverKind::Oracle);
    let savepoints = kind != DriverKind::DuckDb;
    db.run(format!(
        "CREATE TABLE {TABLE} (id INT NOT NULL PRIMARY KEY, name VARCHAR(20))"
    ))
    .await
    .expect("create");
    let rows: Vec<_> = (1..=5).map(insert).collect();
    db.run(rows.join(";\n")).await.expect("rows");

    // Nothing to end.
    db.send(Request::Commit);
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    db.run(insert(6)).await.expect("insert");
    assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6]);
    // SQL Server would make the others wait.
    if kind != DriverKind::SqlServer {
        let (pages, mut rows) = tokio::sync::mpsc::channel(1);
        let sql = format!("SELECT id FROM {TABLE}");
        db.send(Request::Stream { sql, pages });
        let mut seen = 0;
        while let Some(page) = rows.recv().await {
            seen += page.expect("outside").len();
        }
        assert_eq!(seen, 5, "others must not see it");
    }

    // These use a connection of their own, which would wait for this one.
    let columns = ["id", "name"].map(|name| ColumnInfo {
        name: name.into(),
        data_type: "int".into(),
        nullable: false,
        primary_key: name == "id",
    });
    let table = TableRef {
        schema: (!matches!(kind, DriverKind::Sqlite | DriverKind::MySql)).then(|| "any".into()),
        name: TABLE.into(),
    };
    let fields = Fields::from([(0, Value::Int(9)), (1, Value::Null)]);
    let plan = EditPlan::new(kind, &table, &columns, [Change::Insert(&fields)]).expect("plan");
    db.send(Request::ApplyEdits {
        id: 0,
        plan: Arc::new(plan),
    });
    let refused = db.find(|event| match event {
        Event::EditsApplied { result, .. } => Some(result),
        _ => None,
    });
    assert!(refused
        .await
        .is_err_and(|error| error.contains("open transaction")));

    // A mistake undoes its own run only.
    let typo = db.run(format!("SELECT nothing FROM {TABLE}")).await;
    assert!(typo.is_err());
    if savepoints {
        let script = format!("{};\n{}", insert(7), insert(1));
        assert!(db.run(script).await.is_err());
        assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6]);
    } else {
        // Nothing runs on its own until the user has seen that it ended.
        assert_eq!(db.status().await, Status::Ended { failed: true });
        let error = db.run(insert(7)).await.expect_err("over");
        assert!(error.contains("transaction is over"), "{error}");
    }
    assert_eq!(db.ask(Request::Rollback).await, Status::RolledBack);
    assert_eq!(db.ids().await, [1, 2, 3, 4, 5]);

    // A new query closes the open result, however it is read.
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    for sql in [
        format!("SELECT a.id, b.name FROM {TABLE} a CROSS JOIN {TABLE} b"),
        format!("SELECT a.id, UPPER(b.name) FROM {TABLE} a CROSS JOIN {TABLE} b"),
    ] {
        let open = db.start(sql.clone());
        let page = db.answer(open).await.expect("first page");
        assert!(page.rows.len() == 2 && !page.done, "{sql}");
        db.run(format!("UPDATE {TABLE} SET name = 'x' WHERE id = 1"))
            .await
            .expect("update");
        // The pages that were already on their way may still arrive.
        let error = loop {
            db.send(Request::FetchMore { id: open });
            match db.answer(open).await {
                Ok(page) => assert!(!page.done, "{sql}"),
                Err(error) => break error,
            }
        };
        assert!(error.contains("closed this result"), "{error}");
    }
    // Without a newer query, it can be read to its end.
    let open = db.start(format!("SELECT id, name FROM {TABLE}"));
    let mut page = db.answer(open).await.expect("first page");
    let mut seen = page.rows.len();
    while !page.done {
        db.send(Request::FetchMore { id: open });
        page = db.answer(open).await.expect("next page");
        seen += page.rows.len();
    }
    assert_eq!(seen, 5);

    // The commit reads what is left of a script, and does not hide its error.
    let script = |id| format!("SELECT id, name FROM {TABLE};\n{}", insert(id));
    db.run(script(6)).await.expect("first page");
    assert_eq!(db.ask(Request::Commit).await, Status::Committed);
    assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6]);
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    db.run(insert(7)).await.expect("insert");
    let mut status = None;
    if savepoints {
        let open = db.start(script(1));
        db.answer(open).await.expect("first page");
        // The script goes on alone: its error comes before the commit or with it.
        match db.ask(Request::Commit).await {
            Status::NotCommitted { open: true, .. } => {}
            ended => {
                db.answer(open).await.expect_err("the error of the script");
                status = Some(ended);
            }
        }
    }
    let status = match status {
        Some(status) => status,
        None => db.ask(Request::Commit).await,
    };
    assert_eq!(status, Status::Committed);
    assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6, 7]);

    // Cancelling undoes the run, and the rest stays.
    let slow = match kind {
        DriverKind::Postgres => "SELECT pg_sleep(30)".to_owned(),
        DriverKind::MySql => format!("SELECT SLEEP(30) FROM {TABLE}"),
        DriverKind::SqlServer => {
            "SELECT COUNT_BIG(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c"
                .to_owned()
        },
        DriverKind::Oracle => "BEGIN LOOP NULL; END LOOP; END;".to_owned(),
        DriverKind::DuckDb => {
            "SELECT count(*) FROM range(10000000) a, range(1000000) b WHERE a.range + b.range = 7".to_owned()
        }
        // SQLite only stops between two rows.
        _ => "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 4000000) \
              SELECT count(*) FROM c"
            .to_owned(),
    };
    // The servers never finish it, but SQLite does in less than a second.
    let running = Duration::from_millis(if kind == DriverKind::Sqlite { 50 } else { 500 });
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    db.run(insert(8)).await.expect("insert");
    let id = db.start(slow.clone());
    tokio::time::sleep(running).await;
    db.send(Request::Cancel { id });
    if savepoints {
        assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6, 7, 8]);
    } else {
        assert_eq!(db.status().await, Status::Ended { failed: true });
        assert_eq!(db.ask(Request::Rollback).await, Status::RolledBack);
        assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    }
    // A rollback does not wait for the query.
    let id = db.start(slow);
    tokio::time::sleep(running).await;
    assert_eq!(db.ask(Request::Rollback).await, Status::RolledBack);
    assert!(db.answer(id).await.is_err());
    assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6, 7]);

    // The script commits by itself.
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    let commit = match kind {
        DriverKind::Oracle => format!("{};\nBEGIN COMMIT; END;", insert(8)),
        _ => format!("{};\nCOMMIT", insert(8)),
    };
    db.run(commit).await.expect("commit");
    if restarts {
        assert_eq!(db.status().await, Status::Restarted { failed: false });
        db.run(insert(9)).await.expect("insert");
        assert_eq!(db.ask(Request::Rollback).await, Status::RolledBack);
    } else {
        assert_eq!(db.status().await, Status::Ended { failed: false });
        assert_eq!(db.ask(Request::Rollback).await, Status::RolledBack);
    }
    assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6, 7, 8]);

    // MySQL and Oracle commit at every CREATE, and that is said.
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    db.run("CREATE TABLE tx_other (id INT)").await.expect("create");
    if restarts {
        assert_eq!(db.status().await, Status::Restarted { failed: false });
    }
    assert_eq!(db.ask(Request::Rollback).await, Status::RolledBack);
    assert_eq!(db.run("SELECT id FROM tx_other").await.is_ok(), restarts);

    // Disconnecting rolls back.
    assert_eq!(db.ask(Request::Begin).await, Status::Opened);
    db.run(insert(9)).await.expect("insert");
    db.send(Request::Disconnect);
    db.find(|event| matches!(event, Event::Disconnected).then_some(()))
        .await;
    if !matches!(&config, ConnectionConfig::DuckDb { path } if path.as_os_str() == ":memory:") {
        // The server may take a moment to notice.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut db = Client::open(&config).await;
        assert_eq!(db.ids().await, [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
