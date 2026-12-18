# castordb

Lightweight cross-platform SQL client in pure Rust (SQLite &amp; PostgreSQL) — no JVM, Electron, or WebView.

## Status: MVP

- Open a local SQLite file or connect to PostgreSQL (host, port, database, user, password, SSL mode),
  or paste a `postgres://` URL to fill the fields.
- Saved connections: settings in a `connections.toml` file in your config directory, passwords only in the
  OS keychain (Windows Credential Manager, macOS Keychain, Secret Service on Linux), never on disk.
- Sidebar with tables/views; expand a table to see its columns.
- Query tabs (**Ctrl/Cmd+T** new, **Ctrl/Cmd+W** close), each with its own editor and results; queries in
  different tabs stay open independently.
- SQL editor with syntax highlighting: **Ctrl/Cmd+Enter** runs the selection or the statement under the
  cursor, **F5** or **Ctrl/Cmd+Shift+Enter** runs the whole script, **Esc** or *Cancel* stops the query
  (on PostgreSQL the server-side query is cancelled too).
- Paged result grid (500-row blocks, fetched on demand while scrolling) that only renders visible rows.
- Click a cell and press **Ctrl/Cmd+C** (or *Copy cell*); *Export CSV* streams the full result to disk.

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
      sql.rs               dependency-free SQL lexer and statement splitter
      engine.rs            Request/Event channels used by front-ends
    tests/sqlite.rs        end-to-end tests (SQLite)
    tests/postgres.rs      end-to-end tests (PostgreSQL, opt-in)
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

Requires a stable Rust toolchain (1.88+) and a C compiler (SQLite is bundled):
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

## License

MIT
