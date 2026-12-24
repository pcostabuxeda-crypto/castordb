use super::*;
use crate::schema::{Builder, Entity};

fn table(name: &str) -> TableRef {
    TableRef {
        schema: None,
        name: name.into(),
    }
}

fn field(name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: "INTEGER".into(),
        nullable: false,
        primary_key: false,
    }
}

fn diff(a: &Schema, b: &Schema) -> Vec<Difference> {
    compare((a, DriverKind::Sqlite), (b, DriverKind::Sqlite))
}

#[test]
fn directional_changes_are_stable_across_order_and_sqlite_case() {
    let mut a = Builder::new(DriverKind::Sqlite);
    a.column(table("Old"), field("id"));
    a.column(table("Things"), field("CODE"));
    a.column(table("Things"), field("color"));
    let mut b = Builder::new(DriverKind::Sqlite);
    b.column(table("things"), field("size"));
    b.column(
        table("things"),
        ColumnInfo {
            data_type: "integer".into(),
            ..field("code")
        },
    );
    b.column(table("New"), field("id"));
    let (a, b) = (a.finish(), b.finish());
    let changes = diff(&a, &b);
    assert_eq!(
        changes.iter().map(Difference::kind).collect::<Vec<_>>(),
        [Kind::Added, Kind::Removed, Kind::Removed, Kind::Added]
    );
    assert_eq!(changes[0].table, "New");
    // The whole tables do not add their columns; `things` counts once for two columns.
    let one = Counts {
        added: 1,
        removed: 1,
        changed: 0,
    };
    assert_eq!(
        summarize(&changes),
        Summary {
            tables: Counts { changed: 1, ..one },
            columns: one,
        }
    );
    assert_eq!(summarize(&[]), Summary::default());
    assert_eq!(changes[2].column.as_deref(), Some("color"));
    for (x, y) in changes.iter().zip(diff(&b, &a)) {
        assert_eq!(x.before, y.after);
        assert_eq!(x.after, y.before);
    }
}

#[test]
fn changes_to_type_nullability_and_key_membership_are_independent() {
    let schema = |cols: Vec<ColumnInfo>| Schema {
        tables: vec![Entity {
            table: table("orders"),
            columns: cols,
        }],
        ..Schema::default()
    };
    let a = schema(vec![field("id"), field("count"), field("number")]);
    let b = schema(vec![
        ColumnInfo {
            primary_key: true,
            ..field("id")
        },
        ColumnInfo {
            nullable: true,
            ..field("count")
        },
        ColumnInfo {
            data_type: "TEXT".into(),
            ..field("number")
        },
    ]);
    let changes = diff(&a, &b);
    assert_eq!(changes.len(), 3);
    assert!(changes.iter().all(|c| c.kind() == Kind::Changed));
    assert!(changes[1]
        .after
        .as_deref()
        .is_some_and(|s| s.contains("PRIMARY KEY")));
}

#[test]
fn reference_pairs_are_resolved_by_name_across_snapshots() {
    let make = |reverse: bool, target: &str| {
        let mut b = Builder::new(DriverKind::Sqlite);
        let mut names = ["orders", "customers", "users"];
        if reverse {
            names.reverse();
        }
        for name in names {
            b.column(table(name), field("id"));
            b.column(table(name), field("region"));
        }
        b.link(
            "id".into(),
            table("orders"),
            "id".into(),
            table(target),
            "id".into(),
        );
        b.link(
            "region".into(),
            table("orders"),
            "region".into(),
            table("customers"),
            "region".into(),
        );
        b.finish()
    };
    let a = make(false, "customers");
    assert!(diff(&a, &make(true, "customers")).is_empty());
    let changes = diff(&a, &make(true, "users"));
    assert_eq!(changes.len(), 1);
    assert!(changes[0]
        .before
        .as_deref()
        .is_some_and(|s| s.contains("customers.id")));
    assert!(changes[0]
        .after
        .as_deref()
        .is_some_and(|s| s.contains("users.id")));
}

#[test]
fn postgres_scopes_and_quoted_names_remain_distinct() {
    let mut pg = Builder::new(DriverKind::Postgres);
    for (schema, name) in [
        ("public", "orders"),
        ("public", "Orders"),
        ("a.b", "c"),
        ("a", "b.c"),
    ] {
        pg.column(
            TableRef {
                schema: Some(schema.into()),
                name: name.into(),
            },
            field("id"),
        );
    }
    let mut sqlite = Builder::new(DriverKind::Sqlite);
    sqlite.column(table("orders"), field("id"));
    let changes = compare(
        (&sqlite.finish(), DriverKind::Sqlite),
        (&pg.finish(), DriverKind::Postgres),
    );
    assert_eq!(changes.len(), 3);
    assert!(changes.iter().all(|c| c.kind() == Kind::Added));
}

#[test]
fn duckdb_maps_only_main_to_the_default_schema() {
    let mut sqlite = Builder::new(DriverKind::Sqlite);
    sqlite.column(table("orders"), field("id"));
    let mut duck = Builder::new(DriverKind::DuckDb);
    for schema in ["main", "sales"] {
        duck.column(
            TableRef {
                schema: Some(schema.into()),
                name: "orders".into(),
            },
            field("id"),
        );
    }
    let changes = compare(
        (&sqlite.finish(), DriverKind::Sqlite),
        (&duck.finish(), DriverKind::DuckDb),
    );
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].table, "sales.orders");
}

#[test]
fn sql_server_dbo_matches_the_default_schema_of_other_engines() {
    let mut mssql = Builder::new(DriverKind::SqlServer);
    for (schema, name) in [("dbo", "orders"), ("sales", "orders")] {
        mssql.column(
            TableRef {
                schema: Some(schema.into()),
                name: name.into(),
            },
            field("id"),
        );
    }
    let mut mysql = Builder::new(DriverKind::MySql);
    mysql.column(
        TableRef {
            schema: Some("shop".into()),
            name: "orders".into(),
        },
        field("id"),
    );
    let changes = compare(
        (&mysql.finish(), DriverKind::MySql),
        (&mssql.finish(), DriverKind::SqlServer),
    );
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].kind(), Kind::Added);
    assert_eq!(changes[0].table, "sales.orders");
}
