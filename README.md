# castordb

[![CI](https://github.com/pcostabuxeda-crypto/castordb/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/pcostabuxeda-crypto/castordb/actions/workflows/ci.yml)

Lightweight cross-platform SQL client in pure Rust (SQLite &amp; PostgreSQL) — no JVM, Electron, or WebView.

## Status: v0.1 (MVP)

### Try it in ten seconds

Start the app and press **Open sample SQLite DB**: it generates (once) a database with customers, products,
orders and order items, about 800 000 rows (around 5 seconds the first time, instant afterwards), then
click any table to browse it.

### Features

- **Connect**
  - SQLite: pick a file, drop it on the window, or pass it on the command line (`castordb shop.db`).
  - PostgreSQL: host, port, database, user, password and SSL mode, or paste a `postgres://` URL
    (also accepted on the command line). Network and authentication errors are reported at once.
  - Saved connections: settings in a `connections.toml` file in your config directory, passwords only in
    the OS keychain (Windows Credential Manager, macOS Keychain, Secret Service on Linux), never on disk.
- **Explore**: tables and views in the sidebar; click one to preview its rows (streamed, no `LIMIT`
  needed), press **+** to see its columns and types.
- **Query**
  - Tabs (**Ctrl/Cmd+T** new, **Ctrl/Cmd+W** close), each with its own editor and results.
  - SQL syntax highlighting. **Ctrl/Cmd+Enter** runs the selection or the statement under the cursor;
    **F5** or **Ctrl/Cmd+Shift+Enter** runs the whole script.
  - **Esc** or *Cancel* really stops the query: the row stream is dropped, and on PostgreSQL the server is
    told to cancel the statement (`pg_cancel_backend`).
  - The status bar shows the number of rows (or rows affected) and the execution time.
- **Results**
  - Paged grid: 500-row blocks fetched as you scroll; only the visible cells are rendered, so memory
    stays flat whatever the result size.
  - `NULL` is shown in italics on a tinted background.
  - Click a cell, or a row number for the whole row, then **Ctrl/Cmd+C**: rows are copied as
    tab-separated values that paste straight into spreadsheet cells.
  - *Export CSV* streams the full result to disk.

Not in v0.1: SSH tunnels, advanced SSL certificate handling, inline editing of rows, autocompletion,
themes and plugins.

## Layout

```
Cargo.toml                 workspace, shared dependency versions, release profile
crates/
  core/                    castordb-core: no GUI dependencies
    src/
      lib.rs               public API re-exports
      config.rs            ConnectionConfig, PostgresConfig (+ URL parsing), SslMode
      types.rs             Value, ColumnMeta, Page, TableRef, TableInfo, ColumnInfo
      error.rs             DbError
      driver/mod.rs        DatabaseDriver trait + connect()
      driver/sqlite.rs     SQLite driver
      driver/postgres.rs   PostgreSQL driver
      query.rs             QueryCursor (paged, cancellable) + generic row pump
      export.rs            streaming CSV export
      sample.rs            generated sample SQLite database
      sql.rs               dependency-free SQL lexer and statement splitter
      engine.rs            Request/Event channels used by front-ends
    tests/sqlite.rs        end-to-end tests (SQLite)
    tests/postgres.rs      end-to-end tests (PostgreSQL, opt-in)
    tests/sample.rs        sample database content and integrity
  ui/                      castordb-ui: Iced front-end, binary `castordb`
    src/
      main.rs              entry point
      app.rs               state, messages, layout, engine subscription
      sidebar.rs           saved connections + schema tree
      connection_form.rs   connection form and validation
      profiles.rs          connections file + OS keychain
      query_tab.rs         one editor tab: SQL, query state and results
      editor.rs            what to run: selection, statement at cursor or script
      highlighter.rs       SQL syntax highlighting
      grid.rs              virtualised result grid
```

## Build

Requires a stable Rust toolchain (1.94+) and a C compiler (SQLite is bundled):
MSVC Build Tools on Windows, Xcode command-line tools on macOS, `build-essential` on Linux.

```sh
cargo run --release -p castordb-ui    # the app
cargo test --workspace                # tests (PostgreSQL ones are skipped without a server)
```

### PostgreSQL tests

```sh
docker run -d --name castordb-pg -e POSTGRES_PASSWORD=castordb -e POSTGRES_DB=castordb_test \
    -p 127.0.0.1:55432:5432 postgres:17-alpine
CASTORDB_PG_URL=postgres://postgres:castordb@127.0.0.1:55432/castordb_test cargo test --workspace
```

The keychain test touches the real OS credential store, so it only runs on request:
`cargo test -p castordb-ui -- --ignored`.

## Contributing

We use Git Flow (`develop` + `feature/*`, `release/*`, `hotfix/*`), Conventional Commits and pull
requests for every change. Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening one; the changes
are listed in [CHANGELOG.md](CHANGELOG.md).

## License

MIT
