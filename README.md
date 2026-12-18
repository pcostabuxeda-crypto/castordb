# castordb

Lightweight cross-platform SQL client in pure Rust (SQLite &amp; PostgreSQL) — no JVM, Electron, or WebView.

## Status: MVP

- Open a local SQLite file or connect to PostgreSQL (connection URL).
- Sidebar with tables/views; expand a table to see its columns.
- SQL editor: **Ctrl/Cmd+Enter** or **F5** runs, **Esc** or the *Cancel* button stops the query.
- Paged result grid (500-row blocks, fetched on demand while scrolling) that only renders visible rows.
- Click a cell and press **Ctrl/Cmd+C** (or *Copy cell*); *Export CSV* streams the full result to disk.

## Layout

```
Cargo.toml              workspace, shared dependency versions, release profile
crates/
  core/                 castordb-core: no GUI dependencies
    src/
      lib.rs            public API re-exports
      config.rs         ConnectionConfig, DriverKind
      types.rs          Value, ColumnMeta, Page, TableRef, TableInfo, ColumnInfo
      error.rs          DbError
      driver/mod.rs     DatabaseDriver trait + connect()
      driver/sqlite.rs  SQLite driver
      driver/postgres.rs PostgreSQL driver
      query.rs          QueryCursor (paged, cancellable) + generic row pump
      export.rs         streaming CSV export
      engine.rs         Request/Event channels used by front-ends
    tests/sqlite.rs     end-to-end tests
  ui/                   castordb-ui: Iced front-end, binary `castordb`
    src/
      main.rs           entry point
      app.rs            state, messages, layout, engine subscription
      sidebar.rs        connection form + schema tree
      grid.rs           virtualised result grid
```

## Build

Requires a stable Rust toolchain (1.80+) and a C compiler (SQLite is bundled):
MSVC Build Tools on Windows, Xcode command-line tools on macOS, `build-essential` on Linux.

```sh
cargo run --release -p castordb-ui    # the app
cargo test -p castordb-core           # core tests (SQLite)
```

## License

MIT
