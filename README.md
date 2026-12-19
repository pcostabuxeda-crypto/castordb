<h1 align="center">
  <img src="docs/assets/readme-banner.svg" alt="CastorDB — A desktop SQL client built in Rust" width="100%">
</h1>

<p align="center">
  <a href="#build"><b>Build</b></a>
  &nbsp;·&nbsp;
  <a href="#try-it"><b>Try it</b></a>
  &nbsp;·&nbsp;
  <a href="#features"><b>Features</b></a>
  &nbsp;·&nbsp;
  <a href="#shortcuts"><b>Shortcuts</b></a>
  &nbsp;·&nbsp;
  <a href="#contributing"><b>Contributing</b></a>
</p>

<p align="center">
  Browse SQLite and PostgreSQL, run queries and export results on Windows, macOS and Linux.
</p>

<p align="center">
  <a href="https://github.com/pcostabuxeda-crypto/castordb/actions/workflows/ci.yml"><img src="https://github.com/pcostabuxeda-crypto/castordb/actions/workflows/ci.yml/badge.svg?branch=develop" alt="CI on develop"></a>
  &nbsp;
  <a href="https://github.com/pcostabuxeda-crypto/castordb/releases/tag/v0.1.0">v0.1.0 release notes</a>
  &nbsp;·&nbsp;
  <a href="LICENSE">MIT license</a>
</p>

## Build

Version 0.1.0 is available as source code. Install stable Rust 1.94 or newer and a C compiler
for the bundled SQLite library.

| Platform | Build tools |
| --- | --- |
| Windows | Visual Studio Build Tools with **Desktop development with C++** |
| macOS | Xcode Command Line Tools |
| Ubuntu / Debian | `build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev libdbus-1-dev` |

```sh
git clone --branch v0.1.0 https://github.com/pcostabuxeda-crypto/castordb.git
cd castordb
cargo run --release --locked -p castordb-ui
```

The executable is in `target/release/`. You can also launch it with a SQLite file or a
PostgreSQL URL, for example `castordb shop.db` or `castordb postgres://localhost/shop`.

## Try it

1. Click **Open sample SQLite DB**. CastorDB creates a local shop database with 810,500 rows
   across four tables on the first run and reuses it next time.
2. Click **products** in the sidebar to browse the inventory. Open a new tab with
   **Ctrl+T** (**Cmd+T** on macOS).
3. Paste this query and press **Ctrl+Enter** (**Cmd+Enter** on macOS) to find the five
   products with the least stock.

```sql
SELECT name, category, stock
FROM products
ORDER BY stock, id
LIMIT 5;
```

| name | category | stock |
| --- | --- | ---: |
| Eco backpack | Home | 0 |
| Smart bottle | Office | 1 |
| Classic headphones | Outdoor | 2 |
| Smart keyboard | Electronics | 3 |
| Classic notebook | Kitchen | 4 |

Remove `LIMIT 5` and run the query again. Pick CSV, JSON or JSON Lines and choose **Export** to save the full inventory.

## Features

- **Connect.** Drop a SQLite file onto the window or use the file picker. For PostgreSQL,
  paste a URL or enter the host, port, database, user, password and SSL mode.
- **Save connections.** CastorDB keeps profiles in `connections.toml` in your config directory.
  Saved passwords go to Windows Credential Manager, macOS Keychain or Secret Service on Linux.
- **Explore the schema.** Click a table or view to preview rows. Expand it to see
  column names and types.
- **Run SQL.** Each tab has its own editor, syntax highlighting and results. Run a selection,
  a single statement or a script. The status bar shows elapsed time and row counts.
  Cancelling stops the row stream and requests server-side cancellation on PostgreSQL.
- **Browse results.** The grid fetches blocks of 500 rows as you scroll and renders only visible
  cells. A tinted background and italics distinguish `NULL` from text.
- **Copy or export.** Click a cell or a row number to select it. Copied rows paste into
  spreadsheets as tab-separated values. **Export** streams the remaining pages to disk as CSV, JSON or JSON Lines.
- **Import CSV.** Choose **Import CSV** in the tab bar or drop a `.csv` file on the window.
  CastorDB detects the separator, the header row and each column's type, which you can change,
  and previews the first 100 rows. Create a new table or match the CSV columns to an existing one.
  The whole file goes in one transaction: if a value does not fit, or you cancel, nothing is imported.
  Save the file as UTF-8 (in Excel, **CSV UTF-8**). Quoted values can contain separators, quotes and line breaks.

Version 0.1.0 does not support SSH tunnels, advanced SSL certificate settings, inline row
editing, autocomplete, themes or plugins.

### Workspace preview on `develop`

The [Home tab](docs/assets/workspace-home.jpg) and redesigned editor are available on
`develop` ahead of the next release. Filter tables and views in the explorer, toggle the
sidebar with **Ctrl/Cmd+B** and show or hide results with **Ctrl/Cmd+J**.

![SQL editor and product query results in the sample database](docs/assets/workspace-query.jpg)

**Search and filter results on `develop`.** Open `products` in the explorer and press
**Ctrl/Cmd+F**. Choose `stock`, select `<`, enter `10` and press **Apply**. Click
[`price` to sort the matching products](docs/assets/workspace-filter.jpg). Click again for
descending order and once more to remove sorting. **Clear** resets the search, filter and sort.

Explorer previews search the full table and show the generated SQL in the editor.
For custom SQL, filtering and sorting use only loaded rows so your script never runs
again automatically. **Load more** adds rows to that view. Export uses the original query.

**Edit a table preview.** Open a SQLite or PostgreSQL table with a primary key in the
explorer and choose **Edit data**. Double-click a cell to open the [row editor](docs/assets/workspace-edit.jpg).
Use **Add row** or **Delete row** to stage inserts or deletions. **Revert** resets a field
and **Undo** reverses a pending row change. On inserts, **Default** leaves the column out
of the statement. **Empty** writes an empty string and **NULL** writes a database null.

Choose [**Review SQL**](docs/assets/workspace-review.jpg) to inspect the statements, then
**Commit changes** to apply them in one transaction. If a row has changed since you loaded
it, the batch rolls back. Exit and reload the table to see the latest data. Views and
custom SQL results are read-only, as are existing primary keys, binary and multiline cells.

## Shortcuts

Use **Cmd** in place of **Ctrl** on macOS.

| Action | Keys |
| --- | --- |
| Open or close a query tab | **Ctrl+T** / **Ctrl+W** |
| Run the selection or the statement at the cursor | **Ctrl+Enter** |
| Run the entire script | **F5** or **Ctrl+Shift+Enter** |
| Cancel a running query | **Esc** |
| Copy a selected cell or row | **Ctrl+C** |

## Contributing

Start from `develop` for contributions. [CONTRIBUTING.md](CONTRIBUTING.md) covers Git Flow,
Conventional Commits, pull requests and the [quality gates](CONTRIBUTING.md#quality-gates).
See the [changelog](CHANGELOG.md) for release history.

- [castordb-core](crates/core) contains the SQL drivers, query engine, CSV/JSON export and CSV import.
- [castordb-ui](crates/ui) provides the Iced desktop app and talks to the engine over channels.

<details>
<summary>Source tree</summary>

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
      export.rs            streaming CSV, JSON and JSON Lines export
      import.rs            CSV sniffing, preview and transactional import
      sample.rs            generated sample SQLite database
      sql.rs               dependency-free SQL lexer and statement splitter
      engine.rs            Request/Event channels used by front-ends
    tests/sqlite.rs        end-to-end tests (SQLite)
    tests/import.rs        CSV import into SQLite: types, mapping, rollback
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
      import_wizard.rs     CSV import wizard: preview, types, mapping, progress
```

</details>

### Tests

```sh
cargo test --workspace --locked
```

PostgreSQL tests skip when `CASTORDB_PG_URL` is unset. To run them with Docker in a POSIX shell:

```sh
docker run -d --name castordb-pg -e POSTGRES_PASSWORD=castordb -e POSTGRES_DB=castordb_test \
    -p 127.0.0.1:55432:5432 postgres:17-alpine
CASTORDB_PG_URL=postgres://postgres:castordb@127.0.0.1:55432/castordb_test cargo test --workspace --locked
```

The optional keychain test uses your real OS credential store. Run it explicitly with
`cargo test -p castordb-ui -- --ignored`.
