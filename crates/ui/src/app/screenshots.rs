//! Opt-in README captures. Draw the real workspace without a window or pointer.
use super::*;
use crate::{chart, editing::Target};
use castordb_core::{browse::Operator, Value};
use iced::advanced::{
    clipboard, layout, renderer, renderer::Headless, widget::Tree, Layout, Renderer as _, Shell,
};
use iced::{mouse, Font, Pixels, Rectangle, Renderer, Size};
use resvg::tiny_skia::{IntSize, Mask, Pixmap};
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn capture(app: &App, renderer: &mut Renderer, name: &str) -> Result<()> {
    draw(app.view(), renderer, name)
}

fn draw<M>(view: Element<'_, M>, renderer: &mut Renderer, name: &str) -> Result<()> {
    draw_scrolled(view, renderer, name, 0.0)
}

/// Draws the view after turning the wheel down over its center.
fn draw_scrolled<M>(mut view: Element<'_, M>, renderer: &mut Renderer, name: &str, down: f32) -> Result<()> {
    let size = Size::new(1280.0, 820.0);
    let bounds = Rectangle::with_size(size);
    let mut tree = Tree::new(view.as_widget());
    let root = view.as_widget_mut();
    let node = root.layout(&mut tree, renderer, &layout::Limits::new(Size::ZERO, size));
    let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Pixels { x: 0.0, y: -down },
    });
    // Iced resolves the enabled state of buttons on the redraw event.
    let redraw = iced::Event::Window(window::Event::RedrawRequested(iced::time::Instant::now()));
    let center = mouse::Cursor::Available(bounds.center());
    for (event, cursor) in [(wheel, center), (redraw, mouse::Cursor::Unavailable)] {
        root.update(
            &mut tree,
            &event,
            Layout::new(&node),
            cursor,
            renderer,
            &mut clipboard::Null,
            &mut Shell::new(&mut Vec::new()),
            &bounds,
        );
    }
    renderer.reset(bounds);
    root.draw(
        &tree,
        renderer,
        &ui::theme(),
        &renderer::Style {
            text_color: ui::TEXT.get(),
        },
        Layout::new(&node),
        mouse::Cursor::Unavailable,
        &bounds,
    );

    let pixels = Size::new(1920, 1230);
    let rgba = renderer.screenshot(pixels, 1.5, ui::BASE.get());
    let dimensions = IntSize::from_wh(pixels.width, pixels.height).ok_or("Invalid screenshot size")?;
    let image = Pixmap::from_vec(rgba, dimensions).ok_or("Invalid screenshot buffer")?;
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/readme");
    std::fs::create_dir_all(&dir)?;
    image.save_png(dir.join(format!("workspace-{name}.png")))?;
    Ok(())
}

/// Delivers the next event. Foreign keys load in the background after a table
/// preview, so their event does not count as the one a capture waits for.
async fn receive(app: &mut App, events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Result<()> {
    while receive_any(app, events).await? {}
    Ok(())
}

/// Returns whether the event was the foreign keys.
async fn receive_any(
    app: &mut App,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
) -> Result<bool> {
    let event = tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await?
        .ok_or("Sample engine closed")?;
    match &event {
        Event::QueryFailed { error, .. }
        | Event::ConnectFailed(error)
        | Event::ColumnsFailed { error, .. }
        | Event::Explained {
            result: Err(error), ..
        }
        | Event::SchemaLoaded {
            result: Err(error), ..
        } => return Err(error.clone().into()),
        _ => {}
    }
    let keys = matches!((&event, &app.keys), (Event::SchemaLoaded { id, .. }, Keys::Loading(k)) if id == k);
    let _ = app.update(Message::Engine(event));
    Ok(keys)
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_safety() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("store.db");
    castordb_core::sample::ensure_sample_db(&path).await?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    app.form = ConnectionForm::from_sqlite_path(path);
    let _ = app.update(Message::Form(FormMessage::Environment(
        crate::safety::Environment::Production,
    )));
    let _ = app.update(Message::Connect);
    receive(&mut app, &mut events).await?;
    let products = app
        .tables
        .iter()
        .position(|node| node.info.table.name == "products")
        .ok_or("Missing products table")?;
    let _ = app.update(Message::ToggleTable(products));
    receive(&mut app, &mut events).await?;
    let _ = app.update(Message::OpenTable(products));
    receive(&mut app, &mut events).await?;
    assert!(app.safety.read_only);
    capture(&app, &mut renderer, "safety")
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_data_files() -> Result<()> {
    use super::data_files::{message, Action};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    let _ = app.update(Message::DuckDbMemory);
    receive(&mut app, &mut events).await?;
    let _ = app.update(message(Action::Open));
    let _ = app.update(message(Action::Add(vec!["tests/data/orders.csv".into()])));
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "files-preview")?;
    let _ = app.update(message(Action::Analyze));
    receive(&mut app, &mut events).await?;
    let _ = app.update(message(Action::All(false)));
    for index in [1, 2, 4, 5] {
        let _ = app.update(message(Action::Toggle(index, true)));
    }
    capture(&app, &mut renderer, "files")?;

    let _ = app.update(message(Action::Add(vec!["tests/data/orders-april.csv".into()])));
    receive(&mut app, &mut events).await?;
    let _ = app.update(message(Action::MarkAll(true)));
    let _ = app.update(message(Action::Combine));
    receive(&mut app, &mut events).await?; // Columns of each file
    receive(&mut app, &mut events).await?; // Combined preview
    let _ = app.update(message(Action::Origin(true)));
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "files-combined")
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_sqlserver_login() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    app.notice = None;
    let _ = app.update(Message::NewSqlServer);
    for field in [
        FormMessage::Host(r"db.example.com\REPORTS".into()),
        FormMessage::Database("sales".into()),
        FormMessage::WindowsAuth(true),
    ] {
        let _ = app.update(Message::Form(field));
    }
    capture(&app, &mut renderer, "sqlserver-login")
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_duckdb() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    app.notice = None;
    capture(&app, &mut renderer, "home")?;
    let _ = app.update(Message::Form(FormMessage::Kind(
        castordb_core::DriverKind::DuckDb,
    )));
    capture(&app, &mut renderer, "duckdb-form")?;
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    let _ = app.update(Message::DuckDbMemory);
    receive(&mut app, &mut events).await?;
    query(&mut app,"SELECT i AS id, [i, i * 2] AS samples,\n       (i * 1.25)::DECIMAL(10, 2) AS amount\nFROM range(1, 21) AS t(i);");
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "duckdb")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme, needs CASTORDB_CLICKHOUSE_URL"]
async fn render_clickhouse() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let url = std::env::var("CASTORDB_CLICKHOUSE_URL")?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    let _ = app.update(Message::NewClickHouse);
    let _ = app.update(Message::Form(FormMessage::PastedUrl(url.clone())));
    let _ = app.update(Message::Form(FormMessage::Database("castor_demo".into())));
    capture(&app, &mut renderer, "clickhouse-form")?;
    // The editor would ask before running DROP.
    let config = castordb_core::ClickHouseConfig::from_url(&url)?;
    let server = castordb_core::connect(&castordb_core::ConnectionConfig::ClickHouse(config)).await?;
    let setup = "DROP DATABASE IF EXISTS castor_demo;
CREATE DATABASE castor_demo;
USE castor_demo;
CREATE TABLE page_views (at DateTime('UTC'), page LowCardinality(String), country FixedString(2),
    visitor UInt64, ms UInt16, INDEX by_country country TYPE set(100) GRANULARITY 4)
    ENGINE = MergeTree PARTITION BY toYYYYMM(at) ORDER BY (page, at);
CREATE VIEW slow_pages AS SELECT page, quantile(0.95)(ms) AS p95 FROM page_views GROUP BY page;
INSERT INTO page_views SELECT toDateTime('2026-11-01 00:00:00', 'UTC') + number * 5,
    ['/home', '/pricing', '/docs', '/blog', '/login'][1 + sipHash64(number) % 5],
    ['ES', 'FR', 'DE', 'US', 'BR'][1 + sipHash64(number, 1) % 5],
    sipHash64(number, 2) % 90000, 40 + sipHash64(number, 3) % 900 FROM numbers(1000000);";
    let mut cursor = server.execute(setup.into(), castordb_core::QueryOptions::new(10));
    while cursor.next_page().await?.is_some() {}
    let _ = app.update(Message::Connect);
    receive(&mut app, &mut events).await?;
    query(
        &mut app,
        "SELECT toStartOfHour(at) AS hour, page, count() AS views,
       uniq(visitor) AS visitors, quantile(0.95)(ms) AS p95_ms
FROM page_views
WHERE country = 'ES'
GROUP BY hour, page
ORDER BY hour, views DESC;",
    );
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "clickhouse")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme, needs CASTORDB_ORACLE_URL"]
async fn render_oracle() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let mut config = castordb_core::OracleConfig::from_url(&std::env::var("CASTORDB_ORACLE_URL")?)?;
    let server = castordb_core::connect(&castordb_core::ConnectionConfig::Oracle(config.clone())).await?;
    let setup = r#"BEGIN EXECUTE IMMEDIATE 'DROP USER shop CASCADE';
EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -1918 THEN RAISE; END IF; END;
/
CREATE USER shop IDENTIFIED BY "Castor_db1" DEFAULT TABLESPACE sysaux QUOTA UNLIMITED ON sysaux;
GRANT CREATE SESSION, CREATE TABLE, CREATE VIEW, CREATE PROCEDURE TO shop;
CREATE TABLE shop.customers (id NUMBER(10) PRIMARY KEY, name VARCHAR2(80) NOT NULL, country CHAR(2));
CREATE TABLE shop.orders (id NUMBER(10) PRIMARY KEY, customer_id NUMBER(10) NOT NULL REFERENCES shop.customers,
    ordered_at TIMESTAMP(0) NOT NULL, total NUMBER(10, 2) NOT NULL);
CREATE VIEW shop.big_orders AS SELECT * FROM shop.orders WHERE total > 400;
INSERT INTO shop.customers SELECT LEVEL, 'Customer ' || LEVEL,
    DECODE(MOD(LEVEL, 5), 0, 'ES', 1, 'FR', 2, 'DE', 3, 'US', 'BR') FROM dual CONNECT BY LEVEL <= 200;
INSERT INTO shop.orders SELECT LEVEL, 1 + MOD(LEVEL * 7919, 200),
    TIMESTAMP '2026-11-01 00:00:00' + NUMTODSINTERVAL(LEVEL * 20, 'MINUTE'),
    20 + MOD(LEVEL * 104729, 48000) / 100 FROM dual CONNECT BY LEVEL <= 2000"#;
    let mut cursor = server.execute(setup.into(), castordb_core::QueryOptions::new(10));
    while cursor.next_page().await?.is_some() {}

    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    let _ = app.update(Message::NewOracle);
    config.user = "shop".into();
    let url = format!(
        "oracle://shop:Castor_db1@{}:{}/{}",
        config.host, config.port, config.database
    );
    let _ = app.update(Message::Form(FormMessage::PastedUrl(url)));
    capture(&app, &mut renderer, "oracle-form")?;
    let _ = app.update(Message::Connect);
    receive(&mut app, &mut events).await?;
    query(
        &mut app,
        "CREATE FUNCTION with_tax(amount NUMBER) RETURN NUMBER IS
BEGIN
  RETURN ROUND(amount * 1.21, 2);
END;
/
SELECT c.name, c.country, TRUNC(o.ordered_at) AS day, SUM(with_tax(o.total)) AS total
FROM orders o JOIN customers c ON c.id = o.customer_id
GROUP BY c.name, c.country, TRUNC(o.ordered_at)
ORDER BY total DESC;",
    );
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "oracle")
}

#[tokio::test]
#[ignore = "generates libSQL images in target/readme; empties the database of CASTORDB_LIBSQL_URL"]
async fn render_libsql() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let url = std::env::var("CASTORDB_LIBSQL_URL")?;
    let config = castordb_core::LibSqlConfig::from_url(&url)?;
    let server = castordb_core::connect(&castordb_core::ConnectionConfig::LibSql(config)).await?;
    let mut setup = String::from("PRAGMA foreign_keys = OFF;");
    for info in server.list_tables().await? {
        let kind = match info.kind {
            castordb_core::TableKind::View => "VIEW",
            _ => "TABLE",
        };
        let name = info.table.sql_name_for(server.kind());
        setup.push_str(&format!("DROP {kind} {name};"));
    }
    setup.push_str(
        "CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price REAL NOT NULL, stock INTEGER);
         CREATE TABLE orders (id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products,
             units INTEGER NOT NULL);
         CREATE TABLE alerts (id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products,
             missing INTEGER NOT NULL);
         CREATE VIEW low_stock AS SELECT * FROM products WHERE stock < 20;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300)
         INSERT INTO products SELECT i, 'Product ' || i, 5 + (i * 7919 % 9500) / 100.0, i * 31 % 200 FROM n;",
    );
    let mut cursor = server.execute(setup, castordb_core::QueryOptions::new(10));
    while cursor.next_page().await?.is_some() {}

    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    app.notice = None;
    capture(&app, &mut renderer, "libsql-home")?;
    let _ = app.update(Message::NewLibSql);
    capture(&app, &mut renderer, "libsql-form")?;
    let _ = app.update(Message::Form(FormMessage::PastedUrl(url)));
    let _ = app.update(Message::Connect);
    receive(&mut app, &mut events).await?;
    query(
        &mut app,
        "CREATE TRIGGER warn_stock AFTER INSERT ON orders BEGIN
  INSERT INTO alerts (product_id, missing)
  SELECT id, NEW.units - stock FROM products WHERE id = NEW.product_id AND stock < NEW.units;
END;

INSERT INTO orders (product_id, units) SELECT id, 120 FROM products;

SELECT p.name, p.price, p.stock, a.missing
FROM alerts a JOIN products p ON p.id = a.product_id
ORDER BY a.missing DESC;",
    );
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "libsql")
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_readme() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    // Never run the startup tasks that load saved profiles or history.
    let (mut app, _) = App::with_startup(None);
    app.notice = None;
    capture(&app, &mut renderer, "home")?;

    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    let products = app
        .tables
        .iter()
        .position(|node| node.info.table.name == "products")
        .ok_or("Missing products table")?;
    let _ = app.update(Message::ToggleTable(products));
    receive(&mut app, &mut events).await?;
    let _ = app.update(Message::OpenTable(products));
    receive(&mut app, &mut events).await?;

    let _ = app.update(Message::Palette(palette::Action::Open(palette::Scope::All)));
    let _ = app.update(Message::Palette(palette::Action::Move(2)));
    capture(&app, &mut renderer, "commands")?;
    let _ = app.update(Message::Palette(palette::Action::Close));

    let _ = app.update(Message::Diagram(diagram::Action::Open));
    receive(&mut app, &mut events).await?;
    let orders = app
        .tables
        .iter()
        .filter(|node| node.info.kind == castordb_core::TableKind::Table)
        .position(|node| node.info.table.name == "orders")
        .ok_or("Missing orders table")?;
    let _ = app.update(Message::Diagram(diagram::Action::Focus(orders)));
    let _ = app.update(Message::Diagram(diagram::Action::Fit));
    capture(&app, &mut renderer, "diagram")?;
    let _ = app.update(Message::Diagram(diagram::Action::Close));

    for action in [
        Action::Open,
        Action::Column(Some(5)),
        Action::Compare(Operator::Less),
        Action::Value("10".into()),
        Action::Apply,
    ] {
        let _ = app.update(Message::Filter(action));
    }
    receive(&mut app, &mut events).await?;
    let _ = app.update(Message::Filter(Action::Sort(4)));
    receive(&mut app, &mut events).await?;
    assert_eq!(app.tab().grid.row_count(), 10);
    capture(&app, &mut renderer, "filter")?;

    let _ = app.update(Message::NewTab);
    let sql = "-- Products to restock
SELECT sku, name, category, price, stock
FROM products
WHERE stock < 25
  AND category IN ('Electronics', 'Home', 'Outdoor')
ORDER BY stock, name
LIMIT 10;";
    query(&mut app, sql);
    receive(&mut app, &mut events).await?;
    capture(&app, &mut renderer, "query")?;
    ui::set_appearance(ui::Appearance::Light);
    capture(&app, &mut renderer, "light")?;
    ui::set_appearance(ui::Appearance::Dark);

    let _ = app.update(Message::NewTab);
    app.tab_mut().editor = text_editor::Content::with_text(
        "SELECT c.name, c.country,
       (SELECT COUNT(*) FROM orders o
        WHERE o.customer_id = c.id) AS orders
FROM customers c
WHERE c.country = 'Ireland'
ORDER BY orders DESC
LIMIT 10;",
    );
    app.tab_mut().refresh_dirty();
    let _ = app.update(Message::Plan(plan::Action::Open));
    receive(&mut app, &mut events).await?;
    assert!(
        matches!(app.tab().plan.as_ref().and_then(|p| p.result.as_ref()), Some(Ok(steps)) if steps.len() >= 3)
    );
    capture(&app, &mut renderer, "plan")?;
    let _ = app.update(Message::CloseActiveTab);
    let _ = app.update(Message::CloseDiscard);

    query(
        &mut app,
        "SELECT id, name, json_object(
    'sku', sku, 'category', category,
    'inventory', json_object('stock', stock, 'price', price),
    'available', json(iif(stock > 0, 'true', 'false'))
) AS details
FROM products
ORDER BY stock LIMIT 20;",
    );
    receive(&mut app, &mut events).await?;
    let _ = app.update(Message::GridSelect(Selection::Cell { row: 3, column: 2 }));
    let _ = app.update(Message::OpenInspector);
    capture(&app, &mut renderer, "inspector")?;

    query(
        &mut app,
        "SELECT p.name, p.price, p.stock
FROM products AS p
WHERE p.stock < 10
ORDER BY p.price",
    );
    receive(&mut app, &mut events).await?;
    let editor = &mut app.tab_mut().editor;
    editor.perform(text_editor::Action::Move(text_editor::Motion::DocumentStart));
    for _ in "SELECT p.name, p.price, p.".chars() {
        editor.perform(text_editor::Action::Move(text_editor::Motion::Right));
    }
    let _ = app.update(Message::Complete(Completion::Open));
    assert!(app.tab().completion.as_ref().is_some_and(Menu::has_items));
    for _ in 0..4 {
        let _ = app.update(Message::Complete(Completion::Next));
    }
    capture(&app, &mut renderer, "autocomplete")?;

    query(
        &mut app,
        "SELECT category, SUM(stock) AS units, ROUND(AVG(price), 2) AS avg_price
FROM products
WHERE price < 65
GROUP BY category
ORDER BY units DESC;",
    );
    receive(&mut app, &mut events).await?;
    let _ = app.update(Message::Chart(chart::Action::Open));
    let _ = app.update(Message::Chart(chart::Action::Kind(chart::Kind::Pie)));
    capture(&app, &mut renderer, "charts")?;

    // Stage edits in the sample preview and stop at the review screen.
    let _ = app.update(Message::SelectTab(0));
    let _ = app.update(Message::Edit(editing::Action::Start));
    receive(&mut app, &mut events).await?;
    assert!(app.editing.is_some());
    for (row, column, value) in [(1, 5, "48"), (4, 4, "89.95")] {
        let _ = app.update(Message::Edit(editing::Action::Select(
            Target::Existing(row),
            column,
        )));
        let _ = app.update(Message::Edit(editing::Action::Set(Value::Text(value.into()))));
    }
    capture(&app, &mut renderer, "edit")?;
    let _ = app.update(Message::Edit(editing::Action::Review));
    capture(&app, &mut renderer, "review")?;
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_certificates() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::NewPostgres);
    for message in [
        FormMessage::Name("Orders (cloud)".into()),
        FormMessage::Host("orders.db.example.com".into()),
        FormMessage::Database("orders".into()),
        FormMessage::User("reporting".into()),
        FormMessage::SslMode(castordb_core::SslMode::VerifyFull),
        FormMessage::CaFile("~/certs/company-ca.pem".into()),
    ] {
        let _ = app.update(Message::Form(message));
    }
    capture(&app, &mut renderer, "certificates")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_ssh() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::NewPostgres);
    for message in [
        FormMessage::Name("Orders (production)".into()),
        FormMessage::Host("db.internal".into()),
        FormMessage::Database("orders".into()),
        FormMessage::User("reporting".into()),
        FormMessage::ToggleSsh,
        FormMessage::SshEnabled(true),
        FormMessage::SshHost("bastion.example.com".into()),
        FormMessage::SshUser("deploy".into()),
        FormMessage::SshUseKey(true),
        FormMessage::SshKeyPath("~/.ssh/id_ed25519".into()),
    ] {
        let _ = app.update(Message::Form(message));
    }
    app.form
        .offer_host_key("SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".into());
    capture(&app, &mut renderer, "ssh")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_connections() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let mut desktop = Desktop::from_app(App::with_startup(None).0);
    let stock = "-- Check stock across product categories
SELECT category, COUNT(*) AS products,
       SUM(stock) AS units, ROUND(AVG(price), 2) AS avg_price
FROM products
GROUP BY category
ORDER BY units DESC;";
    for (index, (name, sql)) in [
        ("store.db", "SELECT * FROM customers LIMIT 25;"),
        ("warehouse.db", stock),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            let _ = desktop.update(workspaces::Action::New);
        }
        let app = desktop.active_app();
        let (handle, mut events) = engine::spawn(PAGE_SIZE);
        handle.send(Request::OpenSample {
            path: temp.path().join(name),
        })?;
        let _ = app.update(Message::EngineReady(handle));
        receive(app, &mut events).await?;
        receive(app, &mut events).await?;
        query(app, sql);
        receive(app, &mut events).await?;
        assert!(app.tab().grid.row_count() > 0);
    }
    draw(desktop.view(), &mut renderer, "connections")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_results() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    query(
        &mut app,
        "SELECT country, COUNT(*) AS customers FROM customers
GROUP BY country ORDER BY customers DESC;

SELECT status, COUNT(*) AS orders FROM orders GROUP BY status;

SELECT * FROM products ORDER BY price DESC;",
    );
    while app.tab().is_busy() {
        receive(&mut app, &mut events).await?;
    }
    assert!(app.tab().grid.row_count() > 0);
    let _ = app.update(Message::ShowResult(1));
    app.notice = None;
    capture(&app, &mut renderer, "results")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_profile() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    query(
        &mut app,
        "-- Order value bands, without cancelled orders
SELECT o.id, o.status, t.total,
       CASE WHEN o.status <> 'cancelled'
            THEN CAST(t.total / 250 AS INTEGER) * 250 END AS value_band
FROM orders AS o
JOIN order_totals AS t ON t.order_id = o.id
ORDER BY o.id;",
    );
    receive(&mut app, &mut events).await?;
    assert!(app.tab().grid.has_more());
    let _ = app.update(Message::GridSelect(Selection::Cell { row: 2, column: 3 }));
    let _ = app.update(Message::OpenInspector);
    let _ = app.update(Message::InspectorProfile(true));
    let profile = app.tab().grid.column_profile().ok_or("Missing profile")?;
    assert_eq!((profile.rows, profile.nulls), (PAGE_SIZE, PAGE_SIZE / 5));
    app.notice = None;
    capture(&app, &mut renderer, "profile")
}

/// A wrapped line that replaces a long script shows its first row too.
#[tokio::test]
async fn a_short_query_pasted_over_a_long_one_starts_at_the_top() -> Result<()> {
    use iced::advanced::renderer::Headless;
    use text_editor::{Action, Content, Edit, Motion};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    app.home = false;
    let line = "SELECT id, name, email, country, signup_date FROM customers WHERE id > 1; ".repeat(4);
    let mut paint = |app: &App, name| -> Result<Vec<u8>> {
        draw(app.view(), &mut renderer, name)?;
        Ok(renderer.screenshot(Size::new(1280, 820), 1.0, ui::BASE.get()))
    };

    app.tab_mut().editor = Content::with_text(&line);
    app.tab_mut().editor.perform(Action::Move(Motion::DocumentEnd));
    app.tab_mut().refresh_dirty();
    let fresh = paint(&app, "paste-fresh")?;

    app.tab_mut().editor = Content::with_text(&"SELECT 1;\n".repeat(3000));
    for action in [Action::SelectAll, Action::Edit(Edit::Paste(line.into()))] {
        paint(&app, "paste-before")?;
        let _ = app.update(Message::EditorAction(action));
    }
    assert!(paint(&app, "paste-after")? == fresh);
    Ok(())
}

/// Hovering a menu button repaints only that button. tiny-skia ignores the repainted
/// region when it draws a shadow, so shadows pile up until the window turns black.
#[tokio::test]
async fn partial_repaints_leave_the_rest_of_the_grid_menu_alone() -> Result<()> {
    use crate::grid::{GridAction, MenuTarget};
    use iced::advanced::graphics::Viewport;
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    query(&mut app, "SELECT * FROM products;");
    receive(&mut app, &mut events).await?;
    let target = MenuTarget::Cell {
        position: 0,
        column: 1,
    };
    let _ = app.update(Message::Grid(GridAction::Target(target)));
    let _ = app.update(Message::Grid(GridAction::Menu(iced::Point::new(300.0, 20.0))));
    assert!(app.tab().grid.menu_open());

    draw(app.view(), &mut renderer, "grid-menu")?;
    let Renderer::Secondary(renderer) = &mut renderer else {
        return Err("Expected the software renderer".into());
    };
    let (width, height) = (1280, 820);
    let viewport = Viewport::with_physical_size(Size::new(width, height), 1.0);
    let mut pixels = Pixmap::new(width, height).ok_or("Invalid size")?;
    let mut mask = Mask::new(width, height).ok_or("Invalid size")?;
    let mut paint = |pixels: &mut Pixmap, region| {
        renderer.draw(
            &mut pixels.as_mut(),
            &mut mask,
            &viewport,
            &[region],
            ui::BASE.get(),
        );
    };
    paint(&mut pixels, Rectangle::with_size(Size::new(1280.0, 820.0)));
    for tile in 0..8 {
        let (x, y) = (tile % 4 * 320, tile / 4 * 410);
        let before = pixels.clone();
        let region = Rectangle::new(iced::Point::new(x as f32, y as f32), Size::new(320.0, 410.0));
        paint(&mut pixels, region);
        let changed = before
            .pixels()
            .iter()
            .zip(pixels.pixels())
            .enumerate()
            .filter(|(i, (a, b))| {
                let (px, py) = (*i as u32 % width, *i as u32 / width);
                let inside = (x..x + 320).contains(&px) && (y..y + 410).contains(&py);
                a != b && !inside
            })
            .count();
        assert_eq!(changed, 0, "pixels changed outside the region at {x}, {y}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_grid() -> Result<()> {
    use crate::grid::{GridAction, MenuTarget};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    query(
        &mut app,
        "SELECT o.id, c.name AS customer, c.country, o.status,
       o.ordered_at, o.shipped_at, t.items, t.total
FROM orders AS o
JOIN customers AS c ON c.id = o.customer_id
JOIN order_totals AS t ON t.order_id = o.id
ORDER BY o.id;",
    );
    receive(&mut app, &mut events).await?;
    let mut grid = |action: GridAction| {
        let _ = app.update(Message::Grid(action));
    };
    // Keep id and customer in view, hide shipped_at and move total before items.
    grid(GridAction::Pin(0, true));
    grid(GridAction::Pin(1, true));
    grid(GridAction::Hide(5));
    grid(GridAction::HeaderPress(7));
    grid(GridAction::HeaderHover(6));
    grid(GridAction::HeaderRelease);
    // A rectangle with Shift, then one more cell with Ctrl.
    let click = |app: &mut App, modifiers, position, column| {
        let _ = app.update(Message::Grid(GridAction::Pressed(modifiers)));
        let _ = app.update(Message::Grid(GridAction::Click {
            position,
            column: Some(column),
        }));
    };
    click(&mut app, keyboard::Modifiers::empty(), 1, 3);
    click(&mut app, keyboard::Modifiers::SHIFT, 4, 7);
    click(&mut app, keyboard::Modifiers::COMMAND, 6, 2);
    assert_eq!(app.tab().grid.selected_cell_count(), 13);
    app.notice = None;
    capture(&app, &mut renderer, "selection-stats")?;
    let target = MenuTarget::Cell {
        position: 3,
        column: 4,
    };
    let _ = app.update(Message::Grid(GridAction::Target(target)));
    let _ = app.update(Message::Grid(GridAction::Menu(iced::Point::new(612.0, 36.0))));
    assert!(app.tab().grid.menu_open());
    app.notice = None;
    capture(&app, &mut renderer, "grid")?;
    app.tab_mut().export_format = crate::query_tab::ExportChoice::Insert(castordb_core::DriverKind::Postgres);
    capture(&app, &mut renderer, "insert")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_foreign_key() -> Result<()> {
    use crate::grid::{GridAction, MenuTarget};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    let items = app
        .tables
        .iter()
        .position(|node| node.info.table.name == "order_items")
        .ok_or("Missing order_items table")?;
    let _ = app.update(Message::OpenTable(items));
    receive(&mut app, &mut events).await?;
    assert!(receive_any(&mut app, &mut events).await?);
    let target = MenuTarget::Cell {
        position: 3,
        column: 2,
    };
    let _ = app.update(Message::Grid(GridAction::Target(target)));
    let _ = app.update(Message::Grid(GridAction::Menu(iced::Point::new(330.0, 60.0))));
    let [reference] = app.tab().grid.references() else {
        return Err("Expected one foreign key".into());
    };
    let reference = reference.clone();
    app.notice = None;
    capture(&app, &mut renderer, "foreign-key")?;
    let _ = app.update(Message::Grid(GridAction::Choose(Box::new(Message::Grid(
        GridAction::Follow(reference),
    )))));
    receive(&mut app, &mut events).await?;
    assert_eq!(app.tab().title, "products");
    assert_eq!(app.tab().grid.row_count(), 1);
    capture(&app, &mut renderer, "foreign-key-row")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_cte_completion() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?;
    receive(&mut app, &mut events).await?;
    let sql = "WITH inventory AS (
    SELECT category, COUNT(*) AS products,
           SUM(stock) AS units, ROUND(AVG(price), 2) AS avg_price
    FROM products
    GROUP BY category
)
SELECT i.category, i.
FROM inventory AS i
ORDER BY i.units DESC;";
    let editor = &mut app.tab_mut().editor;
    *editor = text_editor::Content::with_text(sql);
    editor.move_to(text_editor::Cursor {
        position: text_editor::Position {
            line: 6,
            column: "SELECT i.category, i.".len(),
        },
        selection: None,
    });
    app.tab_mut().refresh_dirty();
    let _ = app.update(Message::ToggleEditor);
    let _ = app.update(Message::Complete(Completion::Open));
    let menu = app.tab().completion.as_ref().ok_or("Missing CTE menu")?;
    assert!(menu.has_items() && menu.pending.is_empty());
    capture(&app, &mut renderer, "cte-completion")?;
    let _ = app.update(Message::Complete(Completion::Accept(None)));
    assert_eq!(app.tab().editor.text(), sql.replace("i.\n", "i.units\n"));
    assert!(app.tab().query.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_parameters() -> Result<()> {
    use super::params::{Action, Kind};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    query(
        &mut app,
        "SELECT c.name, o.status, o.ordered_at
FROM orders o
JOIN customers c ON c.id = o.customer_id
WHERE c.country = :country
  AND o.id > :after_order
  AND (:status IS NULL OR o.status = :status)
ORDER BY o.id
LIMIT 50;",
    );
    let _ = app.update(Message::Params(Action::Value(0, "Ireland".into())));
    let _ = app.update(Message::Params(Action::Value(1, "100".into())));
    let _ = app.update(Message::Params(Action::Kind(2, Kind::Null)));
    let _ = app.update(Message::Params(Action::Submit));
    receive(&mut app, &mut events).await?;
    assert!(!app.tab().grid.rows().is_empty());
    let _ = app.update(Message::Run(RunScope::All));
    capture(&app, &mut renderer, "parameters")
}

#[tokio::test]
async fn tab_moves_between_parameters_and_never_reaches_the_editor() -> Result<()> {
    use super::params::{tab, Action};
    use iced::advanced::widget::operation::Outcome;
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::Engine(Event::Connected {
        kind: castordb_core::DriverKind::Postgres,
        label: "sample".into(),
        tables: vec![],
    }));
    let _ = app.update(Message::SelectTab(0));
    let mut driver = Driver::new(&app, renderer);
    query(&mut app, "SELECT :a, :b");
    let size = Size::new(1280.0, 820.0);
    // The field that receives a typed character after each Tab.
    let mut typed = |app: &mut App, backwards| {
        let mut next = Some(tab::<()>(backwards));
        while let Some(mut operation) = next.take() {
            let mut view = app.view();
            driver.tree.diff(view.as_widget());
            let root = view.as_widget_mut();
            let limits = layout::Limits::new(Size::ZERO, size);
            let node = root.layout(&mut driver.tree, &driver.renderer, &limits);
            root.operate(
                &mut driver.tree,
                Layout::new(&node),
                &driver.renderer,
                operation.as_mut(),
            );
            if let Outcome::Chain(chained) = operation.finish() {
                next = Some(chained);
            }
        }
        let key = keyboard::Key::Character("x".into());
        let sent = driver.send(
            app,
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyX),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::empty(),
                text: Some("x".into()),
                repeat: false,
            }),
        );
        match sent.as_slice() {
            [] => None,
            [Message::Params(Action::Value(index, _))] => Some(*index),
            other => panic!("{other:?}"),
        }
    };
    // Past the last field nothing has focus, and the next Tab starts again.
    let forward: Vec<_> = (0..4).map(|_| typed(&mut app, false)).collect();
    assert_eq!(forward, [Some(0), Some(1), None, Some(0)]);
    typed(&mut app, false);
    assert_eq!(typed(&mut app, true), Some(0));
    assert_eq!(app.tab().editor.text().trim(), "SELECT :a, :b");
    Ok(())
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_formatter() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    app.tab_mut().editor = text_editor::Content::with_text(
        "-- Best customers per country, with their order size
with totals as (select o.customer_id, count(*) as orders, sum(t.total) as spent from orders o \
join order_totals t on t.order_id = o.id where o.status in ('paid', 'shipped', 'delivered') group by o.customer_id) \
select c.country, c.name, t.orders, case when t.spent > 2000 then 'gold' when t.spent > 500 then 'silver' \
else 'bronze' end as tier from customers c join totals t on t.customer_id = c.id where c.country = 'Ireland' \
order by t.spent desc limit 10;",
    );
    app.tab_mut().refresh_dirty();
    let _ = app.update(Message::ToggleEditor);
    let _ = app.update(Message::Format(crate::formatting::Action::ToggleOptions));
    let _ = app.update(Message::Format(crate::formatting::Action::Run));
    assert!(app.tab().query.is_none(), "formatting must not run SQL");
    capture(&app, &mut renderer, "formatter")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_line_actions() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::SelectTab(0));
    app.tab_mut().editor = text_editor::Content::with_text(
        "SELECT id, name, price\nFROM products\nWHERE stock > 0\nORDER BY price DESC;",
    );
    let _ = app.update(Message::Lines(editor::LineAction::Comment));
    let _ = app.update(Message::Palette(palette::Action::Open(palette::Scope::Commands)));
    let _ = app.update(Message::Palette(palette::Action::Search("line".into())));
    capture(&app, &mut renderer, "line-actions")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_find() -> Result<()> {
    use crate::find::Action as Find;
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    app.tab_mut().editor = text_editor::Content::with_text(
        "SELECT c.name, c.country, COUNT(o.id) AS orders
FROM customers c
JOIN orders o ON o.customer_id = c.id
WHERE c.country = 'Ireland'
GROUP BY c.id
ORDER BY orders DESC;",
    );
    app.tab_mut().refresh_dirty();
    let _ = app.update(Message::ToggleEditor);
    let _ = app.update(Message::Find(Find::Open));
    let _ = app.update(Message::Find(Find::Query("c.".into())));
    let _ = app.update(Message::Find(Find::Replacement("customer.".into())));
    let _ = app.update(Message::Find(Find::Next));
    capture(&app, &mut renderer, "find")
}

/// Opens the comparison of two sample stores, with both schemas loaded.
async fn comparison(
    folder: &std::path::Path,
    baseline: &str,
    target: &str,
) -> Result<(
    Desktop,
    Vec<Arc<castordb_core::schema::Schema>>,
    u64,
    Vec<tokio::sync::mpsc::UnboundedReceiver<Event>>,
)> {
    use workspaces::{Action as Workspace, Command};
    let mut desktop = Desktop::from_app(App::with_startup(None).0);
    let mut engines = Vec::new();
    for (name, sql) in [("store-live.db", baseline), ("store-preview.db", target)] {
        if !engines.is_empty() {
            let _ = desktop.update(Workspace::New);
        }
        let path = folder.join(name);
        std::fs::File::create(&path)?;
        let app = desktop.active_app();
        let (handle, mut events) = engine::spawn(PAGE_SIZE);
        let _ = app.update(Message::EngineReady(handle));
        let _ = app.update(Message::FilePicked(Some(path)));
        receive(app, &mut events).await?;
        query(app, sql);
        receive(app, &mut events).await?;
        engines.push(events);
    }
    let _ = desktop.update(Workspace::Select(1));
    let token = desktop.active_app().next_query_id;
    let _ = desktop.update(Workspace::Compare(Command::Open));
    let mut schemas = Vec::new();
    for (index, events) in engines.iter_mut().enumerate() {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await?
            .ok_or("Engine stopped")?;
        let Event::SchemaLoaded {
            result: Ok(schema), ..
        } = &event
        else {
            return Err("Expected schema snapshot".into());
        };
        schemas.push(schema.clone());
        let _ = desktop.update(Workspace::Scoped(index as u64 + 1, Message::Engine(event)));
    }
    Ok((desktop, schemas, token, engines))
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_comparison() -> Result<()> {
    use castordb_core::{schema::compare::compare, DriverKind::Sqlite};
    use workspaces::{Action as Workspace, Command};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let baseline = "CREATE TABLE customers(id INTEGER PRIMARY KEY, email TEXT, phone TEXT);
        CREATE TABLE orders(id INTEGER PRIMARY KEY, customer_id INTEGER, total REAL NOT NULL, paid INTEGER);
        CREATE TABLE products(id INTEGER PRIMARY KEY, price REAL, stock INTEGER);
        CREATE TABLE legacy_tags(id INTEGER, tag TEXT);";
    let target = "CREATE TABLE customers(id INTEGER PRIMARY KEY, email TEXT NOT NULL, country TEXT);
        CREATE TABLE orders(id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id),
          total NUMERIC NOT NULL, status TEXT NOT NULL);
        CREATE TABLE products(id INTEGER PRIMARY KEY, price REAL, stock INTEGER NOT NULL);
        CREATE TABLE shipments(id INTEGER PRIMARY KEY, order_id INTEGER REFERENCES orders(id), carrier TEXT);";
    let (mut desktop, schemas, token, _engines) = comparison(temp.path(), baseline, target).await?;
    // The headless renderer has no Iced task executor. Deliver the same result explicitly.
    let report = compare((&schemas[0], Sqlite), (&schemas[1], Sqlite));
    assert_eq!(report.len(), 10);
    let _ = desktop.update(Workspace::Compare(Command::Computed(token, Ok(report.into()))));
    draw(desktop.view(), &mut renderer, "compare")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_row_comparison() -> Result<()> {
    use castordb_core::diff::{self, Side};
    use castordb_core::DriverKind::Sqlite;
    use workspaces::compare::data::{Choice, Event as Rows};
    use workspaces::compare::Tab;
    use workspaces::{Action as Workspace, Command};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let baseline = "CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT, price REAL, stock INTEGER);
        INSERT INTO products WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200)
          SELECT i, 'Product ' || i, i * 1.5, i % 40 FROM n;";
    // UPDATE and DELETE would wait for a confirmation.
    let target = "CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT, price REAL, stock INTEGER);
        INSERT INTO products VALUES (1201, 'Desk lamp', 34.5, 12), (1202, 'Bookshelf', 89, 4),
          (8, 'Product 8', 19.95, 8), (21, 'Oak desk', 31.5, 3), (340, 'Product 340', 510, NULL);
        INSERT INTO products WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200)
          SELECT i, 'Product ' || i, i * 1.5, i % 40 FROM n WHERE i NOT IN (8, 21, 77, 340, 902);";
    let (mut desktop, schemas, _, _engines) = comparison(temp.path(), baseline, target).await?;
    let table = schemas[0].tables[0].table.clone();
    let _ = desktop.update(Workspace::Compare(Command::Show(Tab::Rows)));
    for event in [Rows::Table(0, Choice(table.clone())), Rows::Run] {
        let _ = desktop.update(Workspace::Compare(Command::Data(event)));
    }
    // The same comparison, because the headless renderer runs no tasks.
    let mut sides = Vec::new();
    for name in ["store-live.db", "store-preview.db"] {
        let (engine, mut events) = engine::spawn(PAGE_SIZE);
        let path = temp.path().join(name);
        engine.send(Request::Connect(castordb_core::ConnectionConfig::Sqlite { path }))?;
        while !matches!(events.recv().await, Some(Event::Connected { .. })) {}
        sides.push(Side {
            engine,
            kind: Sqlite,
            table: table.clone(),
            columns: schemas[0].tables[0].columns.clone(),
        });
    }
    let sides = <[Side; 2]>::try_from(sides).map_err(|_| "Expected two sides")?;
    let report = diff::compare(&sides, &[0], &Default::default()).await?;
    assert_eq!((report.equal, report.changed, report.only), (1195, 3, [2, 2]));
    let done = Rows::Done(1, Ok(Arc::new(report)));
    let _ = desktop.update(Workspace::Compare(Command::Data(done)));
    draw(desktop.view(), &mut renderer, "compare-rows")
}

#[tokio::test]
#[ignore = "generates a workspace image in target/readme"]
async fn render_copy() -> Result<()> {
    use castordb_core::transfer::Status;
    use workspaces::compare::{copy::Event as Copy, Tab};
    use workspaces::{Action as Workspace, Command};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let live = "CREATE TABLE customers(id INTEGER PRIMARY KEY, name TEXT, email TEXT, country TEXT);
        CREATE TABLE orders(id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id), total REAL);
        CREATE TABLE products(id INTEGER PRIMARY KEY, sku TEXT, price REAL);
        CREATE TABLE stock(id INTEGER PRIMARY KEY, product TEXT REFERENCES products(sku), units INTEGER);
        CREATE TABLE audit_log(at DATETIME, message TEXT);
        INSERT INTO customers WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 840)
          SELECT i, 'Customer ' || i, NULL, 'ES' FROM n;
        INSERT INTO orders WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 9600)
          SELECT i, 1 + i % 840, i * 1.5 FROM n;";
    let preview = "CREATE TABLE products(id INTEGER PRIMARY KEY, sku TEXT, price REAL);";
    let (mut desktop, _, _, mut engines) = comparison(temp.path(), live, preview).await?;
    let copy = |desktop: &mut Desktop, event| {
        let _ = desktop.update(Workspace::Compare(Command::Copy(event)));
    };
    let _ = desktop.update(Workspace::Compare(Command::Show(Tab::Copy)));
    copy(&mut desktop, Copy::MarkAll(true));
    copy(&mut desktop, Copy::Mark(0, false));
    draw(desktop.view(), &mut renderer, "copy-tables")?;
    copy(&mut desktop, Copy::Run);
    loop {
        let event = engines[1].recv().await.ok_or("Engine stopped")?;
        let done = matches!(
            &event,
            Event::Copy {
                status: Status::Done(_),
                ..
            }
        );
        let _ = desktop.update(Workspace::Scoped(2, Message::Engine(event)));
        if done {
            break;
        }
    }
    for (index, events) in engines.iter_mut().enumerate() {
        loop {
            let event = events.recv().await.ok_or("Engine stopped")?;
            let done = matches!(&event, Event::SchemaLoaded { .. });
            let _ = desktop.update(Workspace::Scoped(index as u64 + 1, Message::Engine(event)));
            if done {
                break;
            }
        }
    }
    draw(desktop.view(), &mut renderer, "copy-tables-done")
}

fn query(app: &mut App, sql: &str) {
    app.tab_mut().editor = text_editor::Content::with_text(sql);
    app.tab_mut()
        .editor
        .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
    app.tab_mut().refresh_dirty();
    let _ = app.update(Message::Run(RunScope::All));
}

/// Feeds real window events through the widget tree, as the runtime does, so
/// the grid's mouse areas, scrollables and pointer wrapper are exercised too.
struct Driver {
    tree: Tree,
    renderer: Renderer,
    cursor: iced::Point,
}

impl Driver {
    fn new(app: &App, renderer: Renderer) -> Self {
        let view = app.view();
        Self {
            tree: Tree::new(view.as_widget()),
            renderer,
            cursor: iced::Point::ORIGIN,
        }
    }

    fn send(&mut self, app: &mut App, event: iced::Event) -> Vec<Message> {
        let size = Size::new(1280.0, 820.0);
        let mut messages = Vec::new();
        {
            let mut view = app.view();
            self.tree.diff(view.as_widget());
            let root = view.as_widget_mut();
            let node = root.layout(
                &mut self.tree,
                &self.renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            root.update(
                &mut self.tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Available(self.cursor),
                &self.renderer,
                &mut clipboard::Null,
                &mut Shell::new(&mut messages),
                &Rectangle::with_size(size),
            );
        }
        for message in messages.clone() {
            let _ = app.update(message);
        }
        messages
    }

    fn texts(&mut self, app: &App) -> Vec<(Rectangle, String)> {
        struct Texts(Vec<(Rectangle, String)>);
        impl iced::advanced::widget::Operation for Texts {
            fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
                operate(self);
            }
            fn text(&mut self, _: Option<&iced::advanced::widget::Id>, bounds: Rectangle, text: &str) {
                self.0.push((bounds, text.to_owned()));
            }
        }
        let size = Size::new(1280.0, 820.0);
        let mut texts = Texts(Vec::new());
        let mut view = app.view();
        self.tree.diff(view.as_widget());
        let root = view.as_widget_mut();
        let node = root.layout(
            &mut self.tree,
            &self.renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
        root.operate(&mut self.tree, Layout::new(&node), &self.renderer, &mut texts);
        texts.0
    }

    /// Runs an operation with what it chains, as Iced does.
    fn operate(
        &mut self,
        app: &App,
        height: f32,
        operation: impl iced::advanced::widget::Operation + 'static,
    ) {
        use iced::advanced::widget::operation::Outcome;
        let mut view = app.view();
        self.tree.diff(view.as_widget());
        let root = view.as_widget_mut();
        let limits = layout::Limits::new(Size::ZERO, Size::new(1280.0, height));
        let node = root.layout(&mut self.tree, &self.renderer, &limits);
        let mut next: Option<Box<dyn iced::advanced::widget::Operation>> = Some(Box::new(operation));
        while let Some(mut operation) = next.take() {
            root.operate(
                &mut self.tree,
                Layout::new(&node),
                &self.renderer,
                operation.as_mut(),
            );
            if let Outcome::Chain(chained) = operation.finish() {
                next = Some(chained);
            }
        }
    }

    fn moved(&mut self, app: &mut App, to: iced::Point) -> Vec<Message> {
        self.cursor = to;
        self.send(
            app,
            iced::Event::Mouse(mouse::Event::CursorMoved { position: to }),
        )
    }

    fn press(&mut self, app: &mut App, button: mouse::Button) -> Vec<Message> {
        self.send(app, iced::Event::Mouse(mouse::Event::ButtonPressed(button)))
    }

    fn release(&mut self, app: &mut App, button: mouse::Button) -> Vec<Message> {
        self.send(app, iced::Event::Mouse(mouse::Event::ButtonReleased(button)))
    }
}

impl Driver {
    fn frame(&mut self, app: &App) -> Vec<u8> {
        let size = Size::new(1280.0, 820.0);
        let bounds = Rectangle::with_size(size);
        let mut view = app.view();
        self.tree.diff(view.as_widget());
        let root = view.as_widget_mut();
        let node = root.layout(
            &mut self.tree,
            &self.renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
        let renderer = &mut self.renderer;
        renderer.reset(bounds);
        root.draw(
            &self.tree,
            renderer,
            &ui::theme(),
            &renderer::Style {
                text_color: ui::TEXT.get(),
            },
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &bounds,
        );
        renderer.screenshot(Size::new(1280, 820), 1.0, ui::BASE.get())
    }
}

async fn sample_diagram(backend: &str) -> Result<(App, Driver, tempfile::TempDir)> {
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some(backend))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?;
    receive(&mut app, &mut events).await?;
    let _ = app.update(Message::Diagram(diagram::Action::Open));
    receive(&mut app, &mut events).await?;
    let driver = Driver::new(&app, renderer);
    Ok((app, driver, temp))
}

/// Searches the sample for `customer_id` and clicks the only result.
fn pick_customer_id(app: &mut App, driver: &mut Driver) -> Result<()> {
    let _ = app.update(Message::Diagram(diagram::Action::Search("CUSTOMER_ID".into())));
    let results: Vec<_> = driver
        .texts(app)
        .into_iter()
        .filter(|(_, text)| text == "customer_id")
        .collect();
    let [(bounds, _)] = results.as_slice() else {
        return Err(format!("Expected one result: {results:?}").into());
    };
    driver.moved(app, bounds.center());
    driver.press(app, mouse::Button::Left);
    let picked = driver.release(app, mouse::Button::Left);
    assert!(matches!(
        picked.as_slice(),
        [Message::Diagram(diagram::Action::Focus(_))]
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_diagram_search() -> Result<()> {
    let (mut app, mut driver, _temp) = sample_diagram("tiny-skia").await?;
    pick_customer_id(&mut app, &mut driver)?;
    capture(&app, &mut driver.renderer, "diagram-search")
}

#[tokio::test]
async fn a_system_change_repaints_every_screen() -> Result<()> {
    use iced::theme::Mode;
    let (app, mut driver, _temp) = sample_diagram("tiny-skia").await?;
    let mut desktop = Desktop::from_app(app);
    let dark = driver.frame(desktop.active_app());
    // A fixed theme ignores the system, and only then does the window have its own.
    let _ = desktop.update(workspaces::Action::System(Mode::Light));
    assert!(dark == driver.frame(desktop.active_app()));
    assert!(desktop.theme().is_some());
    ui::set_appearance(ui::Appearance::System);
    let _ = desktop.update(workspaces::Action::System(Mode::Light));
    assert!(desktop.theme().is_none());
    // No dark pixel may survive in the cached tables, background or lists.
    let light = driver.frame(desktop.active_app());
    let dim = |frame: &[u8]| frame.chunks(4).filter(|p| p[0] < 0x40 && p[2] < 0x40).count();
    assert!(dim(&dark) > 900_000 && dim(&light) < 60_000, "{}", dim(&light));
    let _ = desktop.update(workspaces::Action::System(Mode::Dark));
    assert!(dark == driver.frame(desktop.active_app()));
    Ok(())
}

#[tokio::test]
async fn a_picked_column_is_centered_and_stays_highlighted_while_dragging() -> Result<()> {
    let (mut app, mut driver, _temp) = sample_diagram("tiny-skia").await?;
    pick_customer_id(&mut app, &mut driver)?;
    let picked = driver.frame(&app);
    // The canvas spans x 229..1280; its middle is on the centered table.
    let start = iced::Point::new(754.0, 420.0);
    driver.moved(&mut app, start);
    let press = driver.press(&mut app, mouse::Button::Left);
    assert!(matches!(
        press.as_slice(),
        [Message::Diagram(diagram::Action::Select(Some(_)))]
    ));
    assert!(picked == driver.frame(&app), "Pressing changed the highlight");
    assert!(driver
        .moved(&mut app, start + iced::Vector::new(60.0, 30.0))
        .is_empty());
    let preview = driver.frame(&app);
    assert!(preview != picked);
    driver.release(&mut app, mouse::Button::Left);
    assert!(preview == driver.frame(&app), "The diagram jumped on release");
    // Clearing the search removes the highlight.
    let _ = app.update(Message::Diagram(diagram::Action::Search(String::new())));
    assert!(preview != driver.frame(&app));
    Ok(())
}

#[tokio::test]
async fn diagram_motion_stays_local_until_release() -> Result<()> {
    let (mut app, mut driver, _temp) = sample_diagram("tiny-skia").await?;
    for (x, is_table) in [(460.0, true), (250.0, false)] {
        let start = iced::Point::new(x, 155.0);
        assert!(driver.moved(&mut app, start).is_empty());
        let press = driver.press(&mut app, mouse::Button::Left);
        assert!(
            matches!(press.as_slice(), [Message::Diagram(diagram::Action::Select(id))] if id.is_some() == is_table)
        );
        let before = driver.frame(&app);
        for i in 1..=12 {
            let at = start + iced::Vector::new(i as f32 * 4.0, i as f32 * 2.0);
            assert!(driver.moved(&mut app, at).is_empty());
        }
        let preview = driver.frame(&app);
        assert!(preview != before);
        let release = driver.release(&mut app, mouse::Button::Left);
        assert!(
            matches!(release.as_slice(), [Message::Diagram(diagram::Action::Dragged(id, _))] if id.is_some() == is_table)
        );
        assert!(preview == driver.frame(&app), "The diagram jumped on release");
    }
    // A lost release outside the window must not leave the pointer attached.
    driver.press(&mut app, mouse::Button::Left);
    let lost = driver.send(&mut app, iced::Event::Window(iced::window::Event::Unfocused));
    assert!(matches!(
        lost.as_slice(),
        [Message::Diagram(diagram::Action::Dragged(..))]
    ));
    assert!(driver.release(&mut app, mouse::Button::Left).is_empty());
    Ok(())
}

#[tokio::test]
async fn minimap_moves_the_view_and_folds() -> Result<()> {
    let (mut app, mut driver, _temp) = sample_diagram("tiny-skia").await?;
    // The small sample starts folded. Open it with its button in the corner.
    driver.moved(&mut app, iced::Point::new(1253.0, 764.0));
    let press = driver.press(&mut app, mouse::Button::Left);
    assert!(
        matches!(
            press.as_slice(),
            [Message::Diagram(diagram::Action::Minimap(true))]
        ),
        "{press:?}"
    );
    driver.release(&mut app, mouse::Button::Left);
    let before = driver.frame(&app);
    // The minimap sits in the canvas's bottom-right corner.
    let start = iced::Point::new(1100.0, 700.0);
    driver.moved(&mut app, start);
    assert!(driver.press(&mut app, mouse::Button::Left).is_empty());
    driver.moved(&mut app, start + iced::Vector::new(40.0, 20.0));
    let preview = driver.frame(&app);
    assert!(preview != before, "The view did not follow the minimap");
    let release = driver.release(&mut app, mouse::Button::Left);
    assert!(matches!(
        release.as_slice(),
        [Message::Diagram(diagram::Action::PanTo(_))]
    ));
    assert!(preview == driver.frame(&app), "The diagram jumped on release");

    let _ = app.update(Message::Diagram(diagram::Action::Minimap(false)));
    let folded = driver.frame(&app);
    assert!(folded != preview);
    // Folded, the same point pans the diagram itself.
    driver.moved(&mut app, start);
    let press = driver.press(&mut app, mouse::Button::Left);
    assert!(matches!(
        press.as_slice(),
        [Message::Diagram(diagram::Action::Select(_))]
    ));
    driver.release(&mut app, mouse::Button::Left);
    if std::env::var_os("CASTORDB_SAVE_MINIMAP").is_some() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/readme");
        std::fs::create_dir_all(&dir)?;
        for (name, rgba) in [("open", &preview), ("folded", &folded)] {
            let size = IntSize::from_wh(1280, 820).ok_or("Invalid size")?;
            Pixmap::from_vec(rgba.clone(), size)
                .ok_or("Invalid buffer")?
                .save_png(dir.join(format!("minimap-{name}.png")))?;
        }
    }
    Ok(())
}

/// Repeatable benchmark. Include layout, rasterization and readback but
/// exclude PNG encoding, OS presentation and the first few warm-up frames.
#[tokio::test]
#[ignore = "measure diagram drag and pan with --ignored --nocapture"]
async fn measure_diagram_motion() -> Result<()> {
    let backend = std::env::var("CASTORDB_DIAGRAM_RENDERER").unwrap_or_else(|_| "tiny-skia".into());
    let (mut app, mut driver, _temp) = sample_diagram(&backend).await?;
    for (name, x, y) in [
        ("table", 460.0, 155.0),
        ("pan", 250.0, 155.0),
        ("highlighted", 754.0, 420.0),
    ] {
        if name == "highlighted" {
            pick_customer_id(&mut app, &mut driver)?;
        }
        let start = iced::Point::new(x, y);
        driver.moved(&mut app, start);
        let messages = driver.press(&mut app, mouse::Button::Left);
        assert!(messages.iter().any(
            |m| matches!(m, Message::Diagram(diagram::Action::Select(id)) if id.is_some() == (name != "pan"))
        ));
        let mut times = Vec::new();
        for i in 0..28 {
            let now = std::time::Instant::now();
            let to = start + iced::Vector::new(i as f32 * 2.0, i as f32 * 3.0);
            driver.moved(&mut app, to);
            std::hint::black_box(driver.frame(&app));
            if i >= 4 {
                times.push(now.elapsed());
            }
        }
        driver.release(&mut app, mouse::Button::Left);
        times.sort();
        println!("{backend} {name}: median {:?}, p95 {:?}", times[12], times[22]);
    }
    Ok(())
}

#[tokio::test]
async fn drive_grid_with_window_events() -> Result<()> {
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    query(&mut app, "SELECT * FROM orders ORDER BY id;");
    receive(&mut app, &mut events).await?;
    let mut driver = Driver::new(&app, renderer);
    let left = mouse::Button::Left;
    let right = mouse::Button::Right;
    // Centre of the first text that reads `label`, e.g. a header or a menu item.
    let at = |driver: &mut Driver, app: &App, label: &str| -> Result<iced::Point> {
        driver
            .texts(app)
            .into_iter()
            .find(|(_, text)| text == label)
            .map(|(bounds, _)| bounds.center())
            .ok_or_else(|| format!("{label:?} is not on screen").into())
    };
    let header_x = |driver: &mut Driver, app: &App, label: &str| at(driver, app, label).map(|point| point.x);
    let click = |driver: &mut Driver, app: &mut App, point: iced::Point, button| {
        let mut messages = driver.moved(app, point);
        messages.extend(driver.press(app, button));
        messages.extend(driver.release(app, button));
        messages
    };
    let row = |index: f32| 458.0 + 29.0 * index;

    // Drag the status header onto customer_id.
    let status = at(&mut driver, &app, "status")?;
    let customer = at(&mut driver, &app, "customer_id")?;
    driver.moved(&mut app, status);
    driver.press(&mut app, left);
    driver.moved(&mut app, iced::Point::new(status.x - 60.0, status.y));
    driver.moved(&mut app, customer);
    driver.release(&mut app, left);
    assert!(header_x(&mut driver, &app, "status")? < header_x(&mut driver, &app, "customer_id")?);

    // Shift extends a rectangle from the anchor; Ctrl (Cmd on macOS) adds one more cell.
    let id = header_x(&mut driver, &app, "id")?;
    let ordered = header_x(&mut driver, &app, "ordered_at")?;
    let customer = header_x(&mut driver, &app, "customer_id")?;
    click(&mut driver, &mut app, iced::Point::new(id, row(0.0)), left);
    let modifiers = |driver: &mut Driver, app: &mut App, modifiers| {
        driver.send(
            app,
            iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)),
        )
    };
    modifiers(&mut driver, &mut app, keyboard::Modifiers::SHIFT);
    click(&mut driver, &mut app, iced::Point::new(ordered, row(2.0)), left);
    assert_eq!(app.tab().grid.selected_cell_count(), 12);
    modifiers(&mut driver, &mut app, keyboard::Modifiers::COMMAND);
    click(&mut driver, &mut app, iced::Point::new(customer, row(5.0)), left);
    modifiers(&mut driver, &mut app, keyboard::Modifiers::empty());
    assert_eq!(app.tab().grid.selected_cell_count(), 13);
    let (text, label) = app.tab().grid.selected_text().ok_or("Nothing selected")?;
    assert_eq!(label, "13 cells");
    // Rows between the two blocks hold nothing selected, so they are left out.
    assert_eq!(text.split("\r\n").count(), 4, "{text:?}");

    // Right-click a shipped_at cell and hide that column from the menu.
    let shipped = header_x(&mut driver, &app, "shipped_at")?;
    let messages = click(&mut driver, &mut app, iced::Point::new(shipped, row(1.0)), right);
    assert!(app.tab().grid.menu_open(), "{messages:?}");
    assert_eq!(app.tab().grid.selected_cell_count(), 1);
    let hide = at(&mut driver, &app, "Hide shipped_at")?;
    click(&mut driver, &mut app, hide, left);
    assert!(!app.tab().grid.menu_open());
    assert!(at(&mut driver, &app, "shipped_at").is_err());

    // Pin id from its header menu; the wheel then scrolls both panes.
    let id = at(&mut driver, &app, "id")?;
    click(&mut driver, &mut app, id, right);
    let pin = at(&mut driver, &app, "Pin column")?;
    click(&mut driver, &mut app, pin, left);
    let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -3.0 },
    });
    driver.moved(&mut app, iced::Point::new(ordered, row(3.0)));
    let body = driver.send(&mut app, wheel.clone());
    assert!(
        body.iter()
            .any(|message| matches!(message, Message::GridScrolled(_))),
        "{body:?}"
    );
    driver.moved(&mut app, iced::Point::new(id.x, row(3.0)));
    let pinned = driver.send(&mut app, wheel);
    assert!(
        pinned
            .iter()
            .any(|message| matches!(message, Message::Grid(crate::grid::GridAction::PinnedScrolled(_)))),
        "{pinned:?}"
    );

    // Restore puts every column back in its original place.
    click(&mut driver, &mut app, iced::Point::new(ordered, row(4.0)), right);
    let restore = at(&mut driver, &app, "Restore original layout")?;
    click(&mut driver, &mut app, restore, left);
    let order = ["id", "customer_id", "ordered_at", "status", "shipped_at"]
        .map(|label| header_x(&mut driver, &app, label));
    let order = order.into_iter().collect::<Result<Vec<_>>>()?;
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");

    // A plain header click still sorts.
    let status = at(&mut driver, &app, "status")?;
    click(&mut driver, &mut app, status, left);
    let first = driver
        .texts(&app)
        .into_iter()
        .find(|(bounds, _)| {
            (bounds.center_x() - status.x).abs() < 40.0 && bounds.y > 440.0 && bounds.y < 470.0
        })
        .map(|(_, text)| text);
    assert_eq!(first.as_deref(), Some("cancelled"));
    Ok(())
}

/// Where the focused field is on screen, and how many fields there are.
#[derive(Clone, Default)]
struct Focused(
    std::sync::Arc<std::sync::Mutex<(Option<Rectangle>, usize)>>,
    f32,
    f32,
);

impl iced::advanced::widget::Operation for Focused {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        let scrolled = self.1;
        self.1 += std::mem::take(&mut self.2);
        operate(self);
        self.1 = scrolled;
    }

    fn scrollable(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        _: Rectangle,
        _: Rectangle,
        translation: iced::Vector,
        _: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        self.2 = translation.y;
    }

    fn focusable(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        bounds: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        let mut found = self.0.lock().expect("lock");
        found.1 += 1;
        if state.is_focused() {
            found.0 = Some(bounds - iced::Vector::new(0.0, self.1));
        }
    }
}

#[tokio::test]
async fn tab_shows_every_field_of_a_long_connection_form() -> Result<()> {
    use iced::advanced::widget::operation::focusable::{focus_next, focus_previous};
    // The smallest window.
    const HEIGHT: f32 = 540.0;
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::NewPostgres);
    let _ = app.update(Message::Form(crate::connection_form::FormMessage::SshEnabled(
        true,
    )));
    let mut driver = Driver::new(&app, renderer);
    let focused = |driver: &mut Driver, app: &App| {
        let found = Focused::default();
        driver.operate(app, HEIGHT, found.clone());
        let found = found.0.lock().expect("lock");
        *found
    };
    let (_, fields) = focused(&mut driver, &app);
    assert!(fields > 8, "{fields} fields");
    let mut lowest = 0.0_f32;
    let mut highest = f32::MAX;
    for step in 0..2 * fields - 1 {
        if step < fields {
            driver.operate(&app, HEIGHT, focus_next::<()>());
        } else {
            driver.operate(&app, HEIGHT, focus_previous::<()>());
        }
        driver.operate(&app, HEIGHT, crate::focus::show_focused::<()>());
        let (Some(bounds), _) = focused(&mut driver, &app) else {
            return Err(format!("Nothing focused after {step} steps").into());
        };
        assert!(
            bounds.y >= 0.0 && bounds.y + bounds.height <= HEIGHT,
            "step {step}: {bounds:?}"
        );
        lowest = lowest.max(bounds.y);
        highest = highest.min(bounds.y);
    }
    assert!(lowest - highest > 200.0);
    Ok(())
}

#[tokio::test]
async fn arrows_scroll_the_results_to_the_selected_cell() -> Result<()> {
    let (mut app, mut driver, _temp) = sample_diagram("tiny-skia").await?;
    let _ = app.update(Message::Diagram(diagram::Action::Close));
    let columns: Vec<_> = (0..30)
        .map(|index| castordb_core::ColumnMeta {
            name: format!("c{index}"),
            type_name: "TEXT".into(),
        })
        .collect();
    let rows = (0..200)
        .map(|row| {
            (0..30)
                .map(|column| Value::Text(format!("{row}:{column}")))
                .collect()
        })
        .collect();
    let _ = app.update(Message::SelectTab(0));
    app.tab_mut().grid.append(castordb_core::Page {
        columns: Arc::from(columns),
        rows,
        done: true,
        ..castordb_core::Page::default()
    });
    assert!(app.grid_shown());
    let step = Message::Grid(GridAction::Step {
        step: crate::grid::Step::Last,
        extend: false,
    });
    let _ = app.update(step);
    let (row, column) = app.tab().grid.cell_area(199, 29);
    driver.operate(
        &app,
        820.0,
        crate::focus::showing::<()>(crate::grid::body_id(), row, column),
    );
    // Iced reports the new position when it next draws.
    driver.send(
        &mut app,
        iced::Event::Window(iced::window::Event::RedrawRequested(std::time::Instant::now())),
    );
    let last = driver.texts(&app).into_iter().any(|(_, text)| text == "199:29");
    assert!(last, "the last cell is not drawn");
    Ok(())
}

#[tokio::test]
async fn editor_keys_format_undo_redo_and_open_snippets_through_the_widget() -> Result<()> {
    use iced::keyboard::key::{Code, Physical};
    use iced::keyboard::{Location, Modifiers};
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::SelectTab(0));
    let typed = "select 1;";
    app.tab_mut().editor = text_editor::Content::with_text(typed);
    let mut driver = Driver::new(&app, renderer);
    // Focus the editor by clicking inside it.
    driver.moved(&mut app, iced::Point::new(900.0, 250.0));
    driver.press(&mut app, mouse::Button::Left);
    driver.release(&mut app, mouse::Button::Left);
    let key = |driver: &mut Driver, app: &mut App, c: &str, code, modifiers| {
        driver.send(
            app,
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Character(c.into()),
                modified_key: keyboard::Key::Character(c.into()),
                physical_key: Physical::Code(code),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            }),
        )
    };
    let format = key(
        &mut driver,
        &mut app,
        "f",
        Code::KeyF,
        Modifiers::SHIFT | Modifiers::ALT,
    );
    assert!(
        format
            .iter()
            .any(|message| matches!(message, Message::Format(crate::formatting::Action::Run))),
        "{format:?}"
    );
    assert_eq!(app.tab().editor.text(), "SELECT\n  1;");
    key(&mut driver, &mut app, "z", Code::KeyZ, Modifiers::COMMAND);
    assert_eq!(app.tab().editor.text(), typed);
    key(&mut driver, &mut app, "y", Code::KeyY, Modifiers::COMMAND);
    assert_eq!(app.tab().editor.text(), "SELECT\n  1;");
    assert!(app.tab().query.is_none());
    key(
        &mut driver,
        &mut app,
        "k",
        Code::KeyK,
        Modifiers::COMMAND | Modifiers::SHIFT,
    );
    assert!(app.snippets.is_some());
    assert!(app.tab().query.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_session() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    app.session_enabled = Some(true);
    draw_scrolled(app.view(), &mut renderer, "session", 1000.0)
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_snippets() -> Result<()> {
    use super::snippets::Action;
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::SelectTab(0));
    let samples = serde_json::from_str(
        r#"[
        {"name":"Products in stock","folder":"Inventory","sql":"SELECT * FROM products WHERE stock > 0"},
        {"name":"Order totals","folder":"Sales","sql":"SELECT order_id, SUM(quantity * unit_price) FROM order_items GROUP BY order_id"}
    ]"#,
    )?;
    for action in [
        Action::Open,
        Action::Loaded(Ok(samples)),
        Action::Select(2),
        Action::Value(0, "category".into()),
        Action::Value(1, "products".into()),
    ] {
        let _ = app.update(Message::Snippets(action));
    }
    capture(&app, &mut renderer, "snippets")
}

/// Right-clicks `order_items` in the explorer of the sample database.
async fn sample_structure() -> Result<(App, Driver, tempfile::TempDir)> {
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?;
    receive(&mut app, &mut events).await?;
    let mut driver = Driver::new(&app, renderer);
    let texts = driver.texts(&app);
    let (bounds, _) = texts
        .iter()
        .find(|(_, text)| text == "order_items")
        .ok_or("order_items is not in the explorer")?;
    driver.moved(&mut app, bounds.center());
    driver.press(&mut app, mouse::Button::Right);
    let texts = driver.texts(&app);
    let (choice, _) = texts
        .iter()
        .find(|(_, text)| text == "Structure")
        .ok_or("The menu did not open")?;
    // It opens at the pointer.
    assert!(choice.x > bounds.center().x && choice.y > bounds.center().y);
    driver.moved(&mut app, choice.center());
    driver.press(&mut app, mouse::Button::Left);
    driver.release(&mut app, mouse::Button::Left);
    receive(&mut app, &mut events).await?;
    Ok((app, driver, temp))
}

#[tokio::test]
async fn the_menu_of_a_table_shows_its_structure() -> Result<()> {
    let (mut app, mut driver, _temp) = sample_structure().await?;
    let shown: Vec<_> = driver.texts(&app).into_iter().map(|(_, text)| text).collect();
    for expected in [
        "order_items",
        "PRIMARY KEY (id)",
        "FOREIGN KEY (order_id) REFERENCES orders (id)",
        "idx_order_items_order",
        "No triggers",
    ] {
        assert!(shown.iter().any(|text| text == expected), "{expected}: {shown:?}");
    }
    // The view owns the keyboard: nothing can run in the hidden editor.
    let tabs = app.tabs.len();
    let _ = app.update(Message::NewTab);
    assert_eq!(app.tabs.len(), tabs);
    // The SQL can be selected but not changed.
    let edit = text_editor::Action::Edit(text_editor::Edit::Insert('x'));
    let before = driver.frame(&app);
    let _ = app.update(Message::Structure(structure::Action::Editor(edit)));
    assert!(before == driver.frame(&app), "The SQL changed");
    let _ = app.update(Message::Cancel);
    assert!(app.structure.is_none());
    // A late answer must not open the view again.
    let _ = app.update(Message::Engine(Event::StructureLoaded {
        id: 1,
        result: Err("late".into()),
    }));
    assert!(app.structure.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_structure() -> Result<()> {
    let (app, mut driver, _temp) = sample_structure().await?;
    capture(&app, &mut driver.renderer, "structure")
}

/// The active queries of a PostgreSQL server, as if it had just answered.
fn active_queries(read_only: bool) -> Result<App> {
    use crate::activity::Action;
    use castordb_core::{activity::Running, DriverKind};
    let (mut app, _) = App::with_startup(None);
    let (handle, _events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    app.connection = ConnectionState::Connected {
        label: "reporting@orders.db.example.com/orders".into(),
        kind: DriverKind::Postgres,
    };
    app.safety.read_only = read_only;
    let _ = app.update(Message::Activity(Action::Open));
    let id = app.activity.as_ref().ok_or("the view did not open")?.id;
    let query = |id: &str, user: &str, client: &str, seconds, state: &str, sql: &str| Running {
        id: id.into(),
        user: user.into(),
        database: "orders".into(),
        client: client.into(),
        seconds,
        state: state.into(),
        sql: sql.into(),
    };
    let _ = app.update(Message::Engine(Event::QueriesListed {
        id,
        result: Ok(vec![
            query(
                "4121",
                "reports",
                "nightly-report · 10.0.4.17",
                4_980.0,
                "IO DataFileRead",
                "SELECT c.country, date_trunc('month', o.ordered_at) AS month, sum(i.quantity * i.unit_price)\n\
                 FROM orders o JOIN order_items i ON i.order_id = o.id JOIN customers c ON c.id = o.customer_id\n\
                 GROUP BY 1, 2 ORDER BY 1, 2",
            ),
            query(
                "4377",
                "migrations",
                "psql · 10.0.4.9",
                83.4,
                "Blocked by 4121",
                "ALTER TABLE orders ADD COLUMN delivered_at timestamptz",
            ),
            query(
                "4402",
                "shop",
                "web · 10.0.4.21",
                61.2,
                "Blocked by 4377",
                "SELECT * FROM orders WHERE customer_id = $1 ORDER BY ordered_at DESC LIMIT 20",
            ),
            query("4419", "shop", "web · 10.0.4.22", 0.3, "", "UPDATE products SET stock = stock - $1 WHERE id = $2"),
        ]),
    }));
    Ok(app)
}

#[tokio::test]
async fn stopping_an_active_query_asks_first() -> Result<()> {
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let mut app = active_queries(false)?;
    let mut driver = Driver::new(&app, renderer);
    let count = |driver: &mut Driver, app: &App, label: &str| {
        let texts = driver.texts(app);
        texts.iter().filter(|(_, text)| text == label).count()
    };
    assert_eq!(count(&mut driver, &app, "1 h 23 min"), 1);
    assert_eq!(count(&mut driver, &app, "Stop"), 4);
    let texts = driver.texts(&app);
    let (bounds, _) = texts.iter().find(|(_, text)| text == "Stop").ok_or("Stop")?;
    driver.moved(&mut app, bounds.center());
    driver.press(&mut app, mouse::Button::Left);
    driver.release(&mut app, mouse::Button::Left);
    assert_eq!(count(&mut driver, &app, "Stop it"), 1);
    assert_eq!(count(&mut driver, &app, "Stop"), 3);
    let _ = app.update(Message::Activity(crate::activity::Action::Keep));
    assert_eq!(count(&mut driver, &app, "Stop"), 4);
    let _ = app.update(Message::Cancel);
    assert!(app.activity.is_none());

    let app = active_queries(true)?;
    assert_eq!(count(&mut driver, &app, "Stop"), 0, "read-only");
    Ok(())
}

/// The sizes of a PostgreSQL database, as if it had just answered.
fn table_sizes(unused: std::result::Result<(), &str>) -> Result<App> {
    use crate::sizes::Action;
    use castordb_core::sizes::{Index, Size, Sizes, Unused};
    use castordb_core::{DriverKind, TableRef};
    let (mut app, _) = App::with_startup(None);
    let (handle, _events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    app.connection = ConnectionState::Connected {
        label: "reporting@orders.db.example.com/orders".into(),
        kind: DriverKind::Postgres,
    };
    let _ = app.update(Message::Sizes(Action::Open));
    let table = |name: &str| TableRef {
        schema: Some("public".into()),
        name: name.into(),
    };
    let size = |name, rows, data, indexes| Size {
        table: table(name),
        rows: Some(rows),
        data: Some(data),
        indexes: Some(indexes),
    };
    let index = |name: &str, of, bytes| Index {
        table: table(of),
        name: name.into(),
        bytes: Some(bytes),
    };
    let _ = app.update(Message::Sizes(Action::Loaded(Ok(Sizes {
        tables: vec![
            size("order_items", 18_402_311, 2_040_109_465, 1_181_116_006),
            size("events", 9_120_554, 1_932_735_283, 212_860_928),
            size("orders", 4_210_877, 612_368_384, 402_653_184),
            size("customers", 310_442, 88_080_384, 41_943_040),
            size("products", 12_408, 9_437_184, 2_097_152),
            size("countries", 249, 40_960, 16_384),
        ],
        unused: Some(unused.map_err(String::from).map(|()| Unused {
            since: "2026-09-14 03:12".into(),
            indexes: vec![
                index("order_items_discount_idx", "order_items", 413_138_944),
                index("events_old_type_idx", "events", 98_566_144),
                index("customers_phone_idx", "customers", 7_340_032),
            ],
        })),
    }))));
    Ok(app)
}

#[tokio::test]
async fn table_sizes_show_the_tables_and_then_the_unused_indexes() -> Result<()> {
    use crate::sizes::Action;
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let mut app = table_sizes(Ok(()))?;
    let mut driver = Driver::new(&app, renderer);
    let shows = |driver: &mut Driver, app: &App, label: &str| {
        let texts = driver.texts(app);
        texts.iter().any(|(_, text)| text == label)
    };
    assert!(shows(&mut driver, &app, "public.order_items"));
    assert!(shows(&mut driver, &app, "3.0 GiB"));
    assert!(shows(&mut driver, &app, "18,402,311"));
    assert!(!shows(&mut driver, &app, "events_old_type_idx"));
    let texts = driver.texts(&app);
    let label = "Unused indexes  3";
    let (bounds, _) = texts.iter().find(|(_, text)| text == label).ok_or(label)?;
    driver.moved(&mut app, bounds.center());
    driver.press(&mut app, mouse::Button::Left);
    driver.release(&mut app, mouse::Button::Left);
    assert!(shows(&mut driver, &app, "events_old_type_idx"));
    assert!(shows(&mut driver, &app, "94.0 MiB"));
    let since = "since 2026-09-14 03:12 (server time). ";
    assert!(driver.texts(&app).iter().any(|(_, text)| text.contains(since)));
    let _ = app.update(Message::Cancel);
    assert!(app.sizes.is_none());
    // The answer to a view that has closed is dropped.
    let _ = app.update(Message::Sizes(Action::Loaded(Err("late".into()))));
    assert!(app.sizes.is_none());

    // Without permission to see the use of the indexes, the sizes still show.
    let mut app = table_sizes(Err("permission denied"))?;
    assert!(shows(&mut driver, &app, "3.0 GiB"));
    let _ = app.update(Message::Sizes(Action::Unused(true)));
    assert!(shows(&mut driver, &app, "permission denied"));
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_table_sizes() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let mut app = table_sizes(Ok(()))?;
    capture(&app, &mut renderer, "table-sizes")?;
    let _ = app.update(Message::Sizes(crate::sizes::Action::Unused(true)));
    capture(&app, &mut renderer, "unused-indexes")
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_active_queries() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    capture(&active_queries(false)?, &mut renderer, "active-queries")
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_transaction() -> Result<()> {
    use super::transaction::Action;
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    let _ = app.update(Message::Transaction(Action::Begin));
    receive(&mut app, &mut events).await?; // Transaction
    for sql in [
        "INSERT INTO customers (name, email, country, signup_date) VALUES ('Ada', 'ada@example.com', 'ES', '2026-12-26')",
        "-- Look at the change before saving it
SELECT id, name, email FROM customers ORDER BY id DESC;",
    ] {
        query(&mut app, sql);
        receive(&mut app, &mut events).await?;
    }
    app.notice = None;
    capture(&app, &mut renderer, "transaction")
}

/// Looks for `text` in the sample database, as the runtime would.
async fn value_search(app: &mut App, temp: &std::path::Path, text: &str) -> Result<()> {
    use crate::value_search::Action;
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle.clone()));
    receive(app, &mut events).await?; // SamplePrepared
    receive(app, &mut events).await?; // Connected
    let _ = app.update(Message::ValueSearch(Action::Open));
    let _ = app.update(Message::ValueSearch(Action::Edit(text.into())));
    let _ = app.update(Message::ValueSearch(Action::Start));
    let (id, schema) = loop {
        let event = events.recv().await.ok_or("Sample engine closed")?;
        let found = match &event {
            Event::SchemaLoaded { id, result } if app.value_search.waits_for(*id) => {
                Some((*id, Arc::clone(result.as_ref().map_err(Clone::clone)?)))
            }
            _ => None,
        };
        let _ = app.update(Message::Engine(event));
        if let Some(found) = found {
            break found;
        }
    };
    for (index, entity) in schema.tables.iter().enumerate() {
        assert!(app.value_search.running());
        let counts = castordb_core::search::count(
            handle.clone(),
            castordb_core::DriverKind::Sqlite,
            entity.table.clone(),
            entity.columns.clone(),
            text.into(),
        );
        let counts = counts.await.map_err(|error| error.to_string());
        let _ = app.update(Message::ValueSearch(Action::Counted(id, index, counts)));
    }
    assert!(!app.value_search.running());
    Ok(())
}

#[tokio::test]
async fn a_found_value_opens_its_rows_and_keeps_the_search() -> Result<()> {
    use crate::value_search::Action;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    value_search(&mut app, temp.path(), "CUSTOMER42@example.com").await?;
    // Late counts and an unknown column change nothing.
    let _ = app.update(Message::ValueSearch(Action::Counted(0, 0, Ok(vec![(0, 9)]))));
    let _ = app.update(Message::ValueSearch(Action::Show(99, 0)));
    assert!(app.value_search.open);
    let schema = app.value_search.schema().ok_or("schema")?;
    let table = schema
        .tables
        .iter()
        .position(|entity| entity.table.name == "customers")
        .ok_or("customers")?;
    let column = schema.tables[table]
        .columns
        .iter()
        .position(|column| column.name == "email")
        .ok_or("email")?;
    let _ = app.update(Message::ValueSearch(Action::Show(table, column)));
    assert!(!app.value_search.open);
    assert_eq!(app.tab().title, "customers");
    let sql = app.tab().editor.text();
    assert!(
        sql.contains("\"email\"") && sql.contains("'CUSTOMER42@example.com'"),
        "{sql}"
    );
    // The results are still there to look at the next one.
    let _ = app.update(Message::ValueSearch(Action::Open));
    assert!(app.value_search.target(table, column).is_some());
    let _ = app.update(Message::Cancel);
    assert!(!app.value_search.open);
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_value_search() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    value_search(&mut app, temp.path(), "99").await?;
    app.notice = None;
    capture(&app, &mut renderer, "value-search")
}

#[tokio::test]
async fn a_backup_goes_on_behind_and_says_when_it_ends() -> Result<()> {
    use crate::backup::Action;
    use castordb_core::backup::Status;
    let temp = tempfile::tempdir()?;
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.path().join(SAMPLE_FILE_NAME),
    })?;
    let (mut app, _) = App::with_startup(None);
    let _ = app.update(Message::EngineReady(handle));
    receive(&mut app, &mut events).await?; // SamplePrepared
    receive(&mut app, &mut events).await?; // Connected
    let file = temp.path().join("backup.sql");

    // Nothing is written without tables.
    let _ = app.update(Message::Backup(Action::Open));
    let _ = app.update(Message::Backup(Action::MarkAll(false)));
    assert!(app.backup.marked().is_empty());
    let products = app
        .tables
        .iter()
        .position(|node| node.info.table.name == "products");
    let _ = app.update(Message::Backup(Action::Mark(products.ok_or("products")?, true)));
    let _ = app.update(Message::Backup(Action::Picked(Some(file.clone()))));
    assert!(app.backup.running().is_some());
    // A transaction would lock the tables that it reads.
    let _ = app.update(Message::Cancel);
    assert!(!app.backup.open);
    app.transaction_action(super::transaction::Action::Begin);
    assert!(app.transaction.is_none());
    app.notice = None;
    while app.backup.running().is_some() {
        receive(&mut app, &mut events).await?;
    }
    let notice = app.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("rows saved to") && notice.contains("backup.sql"),
        "{notice}"
    );
    let script = std::fs::read_to_string(&file)?;
    assert!(script.contains("INSERT INTO \"products\"") && !script.contains("orders"));

    // Stopping the next one keeps that file.
    let _ = app.update(Message::Backup(Action::Open));
    assert_eq!(app.backup.marked().len(), app.tables.len());
    let _ = app.update(Message::Backup(Action::Picked(Some(file.clone()))));
    let _ = app.update(Message::Backup(Action::Stop));
    while app.backup.running().is_some() {
        receive(&mut app, &mut events).await?;
    }
    assert_eq!(std::fs::read_to_string(&file)?, script);
    // Late news of an unknown backup change nothing.
    assert!(app.backup.update(0, Status::Cancelled).is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_backup() -> Result<()> {
    use castordb_core::backup::{Progress, Status};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    value_search(&mut app, temp.path(), "laia").await?;
    let _ = app.update(Message::Cancel);
    app.notice = None;
    let _ = app.update(Message::Backup(crate::backup::Action::Open));
    app.backup.start(7);
    let progress = Progress {
        table: "order_items".into(),
        tables: 1,
        rows: 48_000,
    };
    app.backup.update(7, Status::Running(progress));
    capture(&app, &mut renderer, "backup")
}

/// Opens the sample database, ready to change its tables.
async fn sample(
    app: &mut App,
    temp: &std::path::Path,
) -> Result<tokio::sync::mpsc::UnboundedReceiver<Event>> {
    let (handle, mut events) = engine::spawn(PAGE_SIZE);
    handle.send(Request::OpenSample {
        path: temp.join(SAMPLE_FILE_NAME),
    })?;
    let _ = app.update(Message::EngineReady(handle));
    receive(app, &mut events).await?; // SamplePrepared
    receive(app, &mut events).await?; // Connected
    Ok(events)
}

/// Runs what the form says, as its button does, and waits for the tables.
async fn run_design(app: &mut App, events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>) -> Result<()> {
    use crate::designer::Action;
    let engine = app.engine.clone().ok_or("engine")?;
    let script = app.designer.as_ref().and_then(|view| view.design());
    let script = script.ok_or("design")?.script()?;
    let _ = app.update(Message::Designer(Action::Run));
    assert!(app.designer.as_ref().is_some_and(|view| view.running()));
    let result = castordb_core::design::run(engine, script).await;
    let result = result.map_err(|error| error.to_string());
    let _ = app.update(Message::Designer(Action::Done(result)));
    // The sample opens a query of its own, which can still be sending.
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv()).await?;
        let event = event.ok_or("Sample engine closed")?;
        let tables = matches!(event, Event::Tables(_));
        let _ = app.update(Message::Engine(event));
        if tables {
            return Ok(());
        }
    }
}

#[tokio::test]
async fn the_form_creates_a_table_and_changes_it() -> Result<()> {
    use crate::designer::{Action, Edit};
    let edit = |app: &mut App, edit| {
        let _ = app.update(Message::Designer(Action::Edit(edit)));
    };
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let mut events = sample(&mut app, temp.path()).await?;
    let _ = app.update(Message::Designer(Action::Create));
    receive(&mut app, &mut events).await?; // SchemaLoaded

    // Nothing runs without a name, and Escape loses no work.
    let _ = app.update(Message::Designer(Action::Run));
    assert!(app.designer.as_ref().is_some_and(|view| !view.running()));
    edit(&mut app, Edit::Table("notes".into()));
    edit(&mut app, Edit::AddColumn);
    edit(&mut app, Edit::Name(1, "body".into()));
    edit(&mut app, Edit::AddIndex);
    edit(&mut app, Edit::IndexName(0, "bodies".into()));
    edit(&mut app, Edit::IndexAdd(0, 1));
    let _ = app.update(Message::Cancel);
    assert!(app.designer.is_some());
    run_design(&mut app, &mut events).await?;
    assert!(app.designer.is_none());
    assert_eq!(app.notice.as_deref(), Some("Created notes"));

    // Its structure opens the form again with what it has.
    let table = app.tables.iter().map(|node| node.info.table.clone());
    let table = table
        .into_iter()
        .find(|table| table.name == "notes")
        .ok_or("notes")?;
    let open = Message::Structure(structure::Action::Open(table.clone()));
    let _ = app.update(open);
    let structure = loop {
        let event = events.recv().await.ok_or("engine closed")?;
        if let Event::StructureLoaded { result, .. } = &event {
            break result.clone()?;
        }
    };
    let _ = app.update(Message::Designer(Action::Modify(table, structure)));
    receive(&mut app, &mut events).await?; // SchemaLoaded
    edit(&mut app, Edit::Name(1, "text".into()));
    edit(&mut app, Edit::DropIndex(0, true));
    run_design(&mut app, &mut events).await?;
    assert_eq!(app.notice.as_deref(), Some("Changed notes"));

    // A failure keeps the form and says why.
    let _ = app.update(Message::Designer(Action::Create));
    receive(&mut app, &mut events).await?; // SchemaLoaded
    edit(&mut app, Edit::Table("notes".into()));
    run_design(&mut app, &mut events).await?;
    assert!(app.designer.as_ref().is_some_and(|view| !view.running()));

    // A read-only connection offers no form.
    let _ = app.update(Message::Designer(Action::Close));
    app.safety.read_only = true;
    let _ = app.update(Message::Designer(Action::Create));
    assert!(app.designer.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_designer() -> Result<()> {
    use crate::designer::{Action, Edit};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let mut events = sample(&mut app, temp.path()).await?;
    let _ = app.update(Message::Designer(Action::Create));
    receive(&mut app, &mut events).await?; // SchemaLoaded
    let link = app
        .designer
        .as_ref()
        .and_then(|view| view.link("customers"))
        .ok_or("customers")?;
    for edit in [
        Edit::Table("invoices".into()),
        Edit::AddColumn,
        Edit::Name(1, "customer_id".into()),
        Edit::Type(1, "INTEGER".into()),
        Edit::Nullable(1, false),
        Edit::References(1, link),
        Edit::AddColumn,
        Edit::Name(2, "code".into()),
        Edit::Nullable(2, false),
        Edit::AddColumn,
        Edit::Name(3, "status".into()),
        Edit::Default(3, "'draft'".into()),
        Edit::AddIndex,
        Edit::IndexName(0, "invoice_codes".into()),
        Edit::IndexUnique(0, true),
        Edit::IndexAdd(0, 1),
        Edit::IndexAdd(0, 2),
    ] {
        let _ = app.update(Message::Designer(Action::Edit(edit)));
    }
    capture(&app, &mut renderer, "table-form")
}

/// Opens the form that adds invented rows to `name`, with its columns read.
async fn open_test_data(
    app: &mut App,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
    name: &str,
) -> Result<()> {
    let mut tables = app.tables.iter().map(|node| node.info.table.clone());
    let table = tables.find(|table| table.name == name).ok_or("table")?;
    let engine = app.engine.clone().ok_or("engine")?;
    engine.send(Request::LoadStructure {
        id: 900,
        table: table.clone(),
    })?;
    let structure = loop {
        let event = events.recv().await.ok_or("engine closed")?;
        if let Event::StructureLoaded { result, .. } = event {
            break result?;
        }
        let _ = app.update(Message::Engine(event));
    };
    let _ = app.update(Message::TestData(test_data::Action::Open(table, structure)));
    while app
        .test_data
        .as_ref()
        .is_some_and(|view| view.request().is_none())
    {
        receive(app, events).await?;
    }
    Ok(())
}

#[tokio::test]
async fn the_form_adds_invented_rows() -> Result<()> {
    use castordb_core::fake::{Maker, Status};
    use test_data::Action;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let mut events = sample(&mut app, temp.path()).await?;
    open_test_data(&mut app, &mut events, "orders").await?;

    // Only a sensible number of rows can be added.
    let ready = |app: &App| app.test_data.as_ref().and_then(|view| view.request());
    for (rows, count) in [("", None), ("0", None), ("x", None), ("1,500", Some(1500))] {
        let _ = app.update(Message::TestData(Action::Rows(rows.into())));
        assert_eq!(ready(&app).map(|(_, count)| count), count, "{rows}");
    }
    let (plan, _) = ready(&app).ok_or("plan")?;
    let customer = plan.fields.iter().find(|field| field.name == "customer_id");
    assert_eq!(customer.ok_or("customer_id")?.maker, Maker::Reference);

    // Escape closes an open list of choices, not the form with what was chosen.
    let _ = app.update(Message::TestData(Action::Choose(3, Maker::Words)));
    let _ = app.update(Message::Cancel);
    assert!(app.test_data.is_some());

    let _ = app.update(Message::TestData(Action::Run));
    assert!(app.test_data.as_ref().is_some_and(|view| view.running()));
    // It stays until it ends.
    let _ = app.update(Message::Cancel);
    assert!(app.test_data.is_some());
    let status = loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv()).await?;
        let event = event.ok_or("Sample engine closed")?;
        let status = match &event {
            Event::Fill { status, .. } => Some(status.clone()),
            _ => None,
        };
        let _ = app.update(Message::Engine(event));
        if let Some(status) = status.filter(|status| !matches!(status, Status::Running(_))) {
            break status;
        }
    };
    assert_eq!(status, Status::Done(1500));
    assert!(app.test_data.as_ref().is_some_and(|view| view.added));
    let _ = app.update(Message::TestData(Action::Close));
    assert!(app.test_data.is_none());

    // A read-only connection offers no form.
    app.safety.read_only = true;
    open_test_data(&mut app, &mut events, "orders").await?;
    assert!(app.test_data.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_test_data() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let mut events = sample(&mut app, temp.path()).await?;
    open_test_data(&mut app, &mut events, "customers").await?;
    capture(&app, &mut renderer, "test-data")
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_table_menu() -> Result<()> {
    use super::table_menu::{Action, Choice};
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let temp = tempfile::tempdir()?;
    let (mut app, _) = App::with_startup(None);
    let _events = sample(&mut app, temp.path()).await?;
    let orders = app.tables.iter().find(|node| node.info.table.name == "orders");
    let orders = orders.ok_or("orders")?.info.clone();
    let _ = app.update(Message::TableMenu(Action::Target(orders)));
    let _ = app.update(Message::TableMenu(Action::At(iced::Point::new(120.0, 522.0))));
    capture(&app, &mut renderer, "table-menu")?;
    let empty = Choice::Remove(castordb_core::design::Removal::Empty);
    let _ = app.update(Message::TableMenu(Action::Choose(empty)));
    capture(&app, &mut renderer, "table-empty")
}
/// Users and permissions of a PostgreSQL server, as if it had just answered.
fn users_and_permissions() -> Result<App> {
    use crate::permissions::Action;
    use castordb_core::permissions::{Access, Account, Accounts, Reach};
    use castordb_core::DriverKind;
    let (mut app, _) = App::with_startup(None);
    let (handle, _events) = engine::spawn(PAGE_SIZE);
    let _ = app.update(Message::EngineReady(handle));
    app.connection = ConnectionState::Connected {
        label: "reporting@orders.db.example.com/orders".into(),
        kind: DriverKind::Postgres,
    };
    let _ = app.update(Message::Permissions(Action::Open));
    let id = app.permissions.as_ref().ok_or("the view did not open")?.id;
    let account = |name: &str, role, note: &str, member_of: &[&str]| Account {
        name: name.into(),
        role,
        note: note.into(),
        member_of: member_of.iter().map(|role| (*role).into()).collect(),
        current: name == "reporting",
    };
    let list = vec![
        account("admin", false, "superuser", &[]),
        account("analysts", true, "", &["readers"]),
        account("migrations", false, "", &[]),
        account("readers", true, "", &[]),
        account("reporting", false, "", &["analysts"]),
        account("shop", false, "", &["readers"]),
    ];
    let _ = app.update(Message::Engine(Event::AccountsListed {
        id,
        result: Ok(Accounts { list, hidden: None }),
    }));
    let table = |name: &str, reaches: &str| {
        let reaches = reaches.chars().map(|reach| match reach {
            'y' => Reach::Everything,
            'c' => Reach::SomeColumns,
            _ => Reach::Nothing,
        });
        let table = castordb_core::TableRef {
            schema: Some("public".into()),
            name: name.into(),
        };
        (table, reaches.collect())
    };
    let access = Access {
        actions: &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "TRUNCATE",
            "REFERENCES",
            "TRIGGER",
            "ALTER",
        ],
        tables: vec![
            table("customers", "c-------"),
            table("invoices", "y-------"),
            table("order_items", "y-------"),
            table("orders", "y-c-----"),
            table("payments", "--------"),
            table("products", "y-------"),
            table("report_runs", "yyyyyyyy"),
            table("staff", "--------"),
        ],
    };
    let _ = app.update(Message::Engine(Event::AccessLoaded {
        id,
        account: "reporting".into(),
        result: Ok(access),
    }));
    Ok(app)
}

#[tokio::test]
async fn permissions_follow_the_chosen_account_and_the_filters() -> Result<()> {
    use crate::permissions::Action;
    let renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    let mut app = users_and_permissions()?;
    let mut driver = Driver::new(&app, renderer);
    let count = |driver: &mut Driver, app: &App, label: &str| {
        let texts = driver.texts(app);
        texts.iter().filter(|(_, text)| text == label).count()
    };
    assert_eq!(count(&mut driver, &app, "some columns"), 2);
    assert_eq!(count(&mut driver, &app, "roles: analysts"), 1);
    let _ = app.update(Message::Permissions(Action::FindTable("ORD".into())));
    assert_eq!(count(&mut driver, &app, "public.order_items"), 1);
    assert_eq!(count(&mut driver, &app, "public.staff"), 0);
    let _ = app.update(Message::Permissions(Action::FindAccount("shop".into())));
    let texts = driver.texts(&app);
    let (bounds, _) = texts.iter().find(|(_, text)| text == "shop").ok_or("shop")?;
    driver.moved(&mut app, bounds.center());
    driver.press(&mut app, mouse::Button::Left);
    driver.release(&mut app, mouse::Button::Left);
    assert_eq!(count(&mut driver, &app, "roles: readers"), 1);
    assert_eq!(count(&mut driver, &app, "Reading its permissions…"), 1);
    let _ = app.update(Message::Cancel);
    assert!(app.permissions.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "generates README images in target/readme"]
async fn render_users_and_permissions() -> Result<()> {
    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0), Some("tiny-skia"))
        .await
        .ok_or("Missing headless renderer")?;
    capture(&users_and_permissions()?, &mut renderer, "permissions")
}
