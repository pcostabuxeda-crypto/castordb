# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Connect to SQL Server named instances using `server\instance` in the form or URL.
  Windows users can sign in with their current Windows account. Use the instance's
  TCP port when SQL Browser is unavailable or the connection uses an SSH tunnel.

- Right-click a table or view in the explorer for a menu: open it, see its structure, copy its name,
  rename or modify it, empty it or drop it. Emptying and dropping show the SQL and ask first, and
  read-only connections do not offer them.
- **Users and permissions**, in the explorer and the command palette, shows the users and roles of a
  PostgreSQL, MySQL, MariaDB, SQL Server, Oracle or ClickHouse server, and what each one can do on
  every table by itself and through its roles. It only reads, never passwords or their hashes, and
  it says when your account cannot see everything.
- Move through the results with the arrows, **Page Up**, **Page Down**, **Home** and **End**, select ranges
  with **Shift** and open a value with **Enter**. **F6** goes from the editor to the results and back.
- **Tab** and **Shift+Tab** go from one field to the next in every form.
- **Table sizes** in the explorer shows how much space each table and its indexes take, in every engine.
  On PostgreSQL, MySQL, SQL Server and Oracle it also lists the indexes that no query has read.
- The core API adds `design::Removal`, the SQL that empties or drops a table in each engine.
- The core API adds the `permissions` module, `Request::ListAccounts`, `Request::LoadAccess` and
  their events.
- The core API adds the `sizes` module.

### Changed

- A right click on a table opens this menu. Before, it opened the structure.

### Fixed

- **Swap** in **Compare or copy** no longer leaves the names of the two databases half drawn. The same
  goes for any list whose value changes on its own.
- The explorer lists the tables again after a script that creates, changes or drops them, or when its
  transaction ends.
- Scrolling a SQL editor no longer leaves part of an old row over the first one.
- Pasting one long line over a longer script shows it from its first row.

## [0.7.0] - 2026-12-27

### Added

- A script with several queries shows every result, each in its own tab under the editor. Before,
  only the first one was shown. If a statement fails, the results before it stay.
- The core API adds `Page::result`, `Page::complete`, `Page::cut`, `KEPT_ROWS` and the `rest` field
  of `Request::Export`. A page that is `complete` but not `done` is followed by the next result.
- Folders for saved connections. **Import connections** and **Export connections** move them between
  computers in a file that never has passwords.
- Zoom the whole window from 80% to 200% with **Ctrl/Cmd and +**, **Ctrl/Cmd and -** and
  **Ctrl/Cmd+0**, or from the home page. CastorDB remembers the size.
- Import Excel, OpenDocument, JSON and Parquet files into a table of any engine, with the same preview,
  type choice and single transaction as CSV. **Import CSV** is now **Import file**.
- The core API adds `import::Format`, `import::Options` and `import::local_literal`, and renames
  `import_csv` to `import_file` and `CsvPreview` to `Preview`.
- **Functions and procedures** in the explorer lists the ones in the database and opens their code
  in a query tab. It works on PostgreSQL, MySQL, MariaDB, SQL Server, Oracle, ClickHouse and DuckDB.
- The core API adds the `routines` module, `Request::ListRoutines`, `Request::LoadRoutine`,
  `Event::RoutinesListed` and `Event::RoutineLoaded`.
- Transactions for SQLite, DuckDB, PostgreSQL, MySQL, MariaDB, SQL Server and Oracle. Click
  **Begin transaction**, run your changes, look at the result and then **Commit** or **Roll back**.
  A run that fails undoes only itself where the engine allows it. Disconnecting or closing
  asks first.
- **Find a value** looks for a text in every table and column of a database, counts the rows
  that have it and opens them with one click.
- Create and modify tables with a form for columns, types, keys and indexes that always shows
  the SQL before it runs.
- **Back up** saves the tables and views you choose, with their rows, in one SQL file that
  creates them again on the same engine.
- **Copy tables** takes tables with their rows, primary keys and foreign keys from one
  connection to another, even to a different engine. The **Compare** button is now called
  **Compare or copy**.
- **Compare rows** can write the SQL that gives the target the same rows as the baseline. It opens
  in a new tab, to check it before you run it.
- **Compare schemas** can write the SQL that gives the target the same tables and columns as the
  baseline. Statements that would delete data are left as comments.
- **Test data**, in the structure of a table, fills it with invented rows that look real and respect its
  types, unique columns and foreign keys.
- Scripts for MySQL can have `DELIMITER` lines, as in files made by `mysqldump`.
- The core API adds the `search` module.
- The core API adds the `design` module.
- The core API adds the `backup` module, `Request::Backup`, `Event::Backup` and `Structure::parts`.
- The core API adds the `schema::compare::script` module.
- The core API adds the `fake` module, `Request::Fill` and `Event::Fill`.
- The core API adds the `sync` module and `Request::ReadStructure`.
- The core API adds the `transfer` module, `Request::Copy` and `Event::Copy`.
- The core API adds the `transaction` module, `DatabaseDriver::begin`, `Request::Begin`,
  `Request::Commit`, `Request::Rollback` and `Event::Transaction`.
- The Windows executable shows its product name, description and version under
  **Properties > Details**.
- A [code signing policy](CODE_SIGNING.md) with the privacy policy, and
  uninstall instructions in the README. Releases are not signed yet.

### Changed

- Imports into DuckDB, MySQL, MariaDB and SQL Server write many rows at a time and take
  much less time.

### Fixed

- **Compare rows** no longer lists the same moment as changed when the two engines write its
  time zone in different ways.
- DuckDB columns of type `TIMESTAMPTZ` can be read. Every query with one failed.
- Imports into ClickHouse and libSQL no longer lose the last digit of some decimal numbers.
- SQL Server columns of type `xml` no longer show as `xml(max)`.
- A script no longer waits until you have scrolled through a long result to run the statements
  after it.
- **Run** takes the whole of a SQL Server procedure, function or trigger, and of a MySQL one between
  `DELIMITER` lines, instead of stopping at its first `;`.
- A script that fails after its own `BEGIN` no longer leaves the transaction open, which could
  lock a SQLite file or make later PostgreSQL queries fail.
- The window closes even if the session recovery copy cannot be saved, unless there are
  unsaved drafts to keep. Saving now waits for a moment when an antivirus or another
  program is using the file.
- `INSERT` statements for Oracle write line breaks as `CHR(10)`, because SQL*Plus stops at a line
  that ends in `;` even inside a text.

## [0.6.0] - 2026-12-25

### Added

- Compare the rows of two tables from different connections, even in different
  engines. Choose **Compare**, then **Rows**, to count the equal, added, removed and
  changed rows and see the old and new values. The **Compare schemas** button is now
  called **Compare**.
- The core API adds the `diff` module and `Request::Stream`.
- See the **Active queries** of a PostgreSQL, MySQL, MariaDB, SQL Server, ClickHouse
  or Oracle server: user, program, time, SQL and what blocks each one. **Stop** cancels one after
  asking. Read-only connections cannot stop queries.
- The core API adds the `activity` module, `DatabaseDriver::running_queries` and
  `DatabaseDriver::stop_query`, and `DbError::Finished`.
- **verify-full** SSL mode for PostgreSQL, MySQL, MariaDB, SQL Server, ClickHouse and
  Oracle. It refuses a server whose certificate has expired, names another host or comes from an
  unknown authority, also through an SSH tunnel. CastorDB trusts the system's certificates
  and, if you choose one, your own CA file.
- The core API adds `SslMode::VerifyFull`, `DbError::Certificate` and a `ca_file` field in
  the server configurations.
- Copy rows as `INSERT` statements with **Copy selection as** or **Copy row as**, and
  export a whole result as a `.sql` file for any of the supported engines. Exported
  files hold up to 500 rows per statement and handle SQL Server `IDENTITY` columns.
- The core API adds `InsertInto` and `export::Output`. `export` and `Request::Export`
  now take an `Output`, which an `ExportFormat` converts into.
- Connect to ClickHouse over its HTTP interface, with TLS or an SSH tunnel. Browse,
  filter and export tables, run scripts, cancel queries, see plans, structure and
  diagrams, compare schemas and import CSV files. ClickHouse has no transactions, so
  table previews are read-only there and a failed import into an existing table can
  leave rows behind; the import wizard says so.
- The core API adds `DriverKind::ClickHouse`, `ClickHouseConfig` and `ClickHouseDriver`.
- Connect to Oracle Database by service name, with TLS or an SSH tunnel and without
  installing Oracle's client. Browse, filter, edit and export tables, run SQL and PL/SQL
  scripts, cancel queries, see plans, structure and diagrams, compare schemas and import
  CSV files. A script is one transaction, and a line with only `/` ends a PL/SQL block.
- The core API adds `DriverKind::Oracle`, `OracleConfig`, `OracleDriver` and
  `params::statement_at`.
- Connect to Turso databases and other libSQL servers with a `libsql://` URL and an auth
  token, over TLS with a checked certificate or through an SSH tunnel. Browse, filter,
  edit and export tables, run scripts with triggers and transactions, cancel queries, see
  plans, structure and diagrams, compare schemas and import CSV files.
- The core API adds `DriverKind::LibSql`, `DriverKind::is_sqlite`, `LibSqlConfig` and
  `LibSqlDriver`.
- Passwords without quotes after `IDENTIFIED BY` are left out of the query history.
- Light theme. Choose **Dark**, **Light** or **System** on the home page or in the
  command palette. The change applies at once, and charts and diagrams are exported
  with the colors on screen. CastorDB still starts dark until you choose another.
- See the structure of a table or view. Right-click it in the explorer to list its keys,
  indexes and triggers beside the SQL that creates it, ready to copy. PostgreSQL and SQL
  Server do not keep that SQL for tables, so CastorDB writes it from their catalog.
- The core API adds `DatabaseDriver::structure` and the `structure` module.
- Search the schema diagram by column as well as by table. Each matching table
  is listed once with the column that matches; choosing it centers the table and
  highlights the column. Typing no longer moves the view, and clearing the search
  keeps the zoom and position. Exported SVG files leave the highlight out.
- Summarize a schema comparison with counts of added, removed and changed tables
  and columns. **Export Markdown** saves all differences as a readable report, and
  **Export filtered** saves only those that match the search and category. The JSON
  export is unchanged.
- The core API adds `Counts`, `Summary` and `summarize` to `schema::compare`.
- Combine CSV, Parquet or JSON files of one format in the DuckDB data file
  explorer. Tick the files and choose **Combine** to line up their columns by
  name with `union_by_name`, preview rows from several of them and open the SQL in
  a new tab. An optional column holds the source file name. The explorer lists
  columns that are missing or have another type in some files, and explains why
  files cannot be combined.
- Complete common table expressions (CTEs) in the SQL editor. Type a CTE name
  after `FROM` or `JOIN`, or type its alias and a dot to see declared columns,
  simple column references and `AS` aliases without executing the query.
- Query parameters. Write `:name` in a query and CastorDB asks for the value
  before **Run**, **Run all** or **Explain**. Values can be text, numbers or
  `NULL`, are quoted for each engine and stay filled in until you
  close the workspace. The editor and query history keep the query as written.
- Select multiple result cells to see counts, NULLs, sum, average, minimum
  and maximum without running another query. Overlapping ranges count each
  cell once, and large selections are summarized in the background.
- **Open referenced row** in the grid menu of a table. Right-click a foreign key
  value to open the row it points to in a new tab. Composite keys filter by
  every column, and keys can lead to another schema. The entry is disabled when
  the key is NULL, and does not appear in the results of your own queries.

### Changed

- PostgreSQL URLs with `sslmode=verify-ca` or `verify-full`, or with `require` and
  `sslrootcert`, now check the certificate. CastorDB used to connect without checking it.

### Fixed

- Choosing a server after SQLite or DuckDB in the connection form fills in the port, user
  and SSL mode of that server. It used to keep PostgreSQL's, such as port 5432 for MySQL.
- DuckDB lists, structs and maps show quotes around text that needs them, such as
  `['a,b', c]`, so one text with a comma no longer looks like two.
- Editing a SQL Server cell no longer drops a backslash at the end of a line together
  with its line break.
- The schema diagram's minimap no longer covers a table in small schemas. With up to
  nine tables it starts folded; its button in the corner opens it.
- The grid menu no longer turns black when the pointer moves over the **JSON**,
  **CSV** and **Markdown** buttons.
- The Windows app starts on PCs without the Microsoft Visual C++ Redistributable.
  Its runtime is now part of `castordb.exe`.

## [0.5.0] - 2026-12-22

### Added

- **Whole word** and **In selection** options in the editor's find and replace
  bar. Whole word skips matches inside longer names, such as `id` in
  `customer_id`. In selection limits the search to the text selected when the
  bar opened; stepping through matches keeps that block, and **Replace all**
  changes only what lies inside it, in one step that Ctrl+Z undoes.
- Copy a rectangular range of results as CSV, JSON or Markdown with
  **Copy selection as** in the grid menu. It follows local filters, sorting,
  the displayed column order and hidden columns. Separate ranges get an
  explanation instead of a copy that would fill gaps with other cells.
- Filter the query history by connection, by period (last 24 hours, 7 days or
  30 days) and by minimum duration, together with the search, favorites and
  failed filters. The panel shows how many queries match, and **Reset filters**
  shows them all again without touching the saved history.
- Navigate large schema diagrams with a foldable minimap in the bottom-right
  corner. It shows every table and the visible area, follows zoom, table moves
  and **Auto layout**, and moves the view on a click or drag. Exported SVG files
  leave it out.
- Export results to Excel (`.xlsx`) and Apache Parquet from the **Export** menu,
  on every driver. Both stream in batches with flat memory and keep numbers,
  booleans and NULL values. Excel files get a bold, frozen and filtered header,
  continue on new sheets past 1,048,576 rows and never turn database text into
  formulas. Parquet files get one typed column per result column.
- Cancel a running export with **Cancel** or Esc. A cancelled or failed export
  of any format leaves the chosen file untouched and removes its partial copy.
- The core API adds `Xlsx` and `Parquet` to `ExportFormat`, an `Export` variant
  to `DbError`, a `CancellationToken` argument to `export::export`, a
  `cells_truncated` field to `ExportSummary` and `Event::ExportFinished`, and an
  `Event::ExportCancelled` engine event.
- Opt in to encrypted session recovery. Reopen SQL files, unsaved drafts, cursor
  positions and sidebars across workspaces without reconnecting or running SQL.
- Save SQL snippets in folders and search them with Ctrl/Cmd+Shift+K. Fill in
  reusable variables, preview the SQL and insert it without running it. Includes
  examples for every engine and JSON import and export.
- Explore local Parquet, CSV and JSON files in a writable DuckDB workspace.
  Preview rows, analyze column statistics and open a query for selected columns
  in a new tab without importing the data.
- Comment, move or duplicate SQL lines from the editor or command palette.
  Use Ctrl/Cmd+/ for comments, Alt+Up/Down to move and Shift+Alt+Up/Down to
  duplicate. Each action can be undone in one step.
- Open existing DuckDB files and start private in-memory sessions. Query local
  Parquet, JSON and CSV files, inspect schemas and plans, edit keyed tables
  and export paged results. Drop Parquet or JSON to prepare a preview query.
- The core API adds `DuckDb` variants to `DriverKind`, `ConnectionConfig` and
  `DbError`. Update exhaustive matches when upgrading.
- Connect to PostgreSQL, MySQL, MariaDB and SQL Server through an SSH tunnel,
  set in the new **SSH Tunnel** section of the connection form. Log in with a
  password or a private key. Host keys are checked against `~/.ssh/known_hosts`
  or confirmed by fingerprint on first connect, and SSH secrets are kept in the
  OS keychain. Each workspace's tunnel closes with its connection.
- The core API adds an `ssh` field to `PostgresConfig`, `MySqlConfig` and
  `SqlServerConfig`, `Ssh` and `UnknownHostKey` variants to `DbError` and an
  `Event::HostKeyUnknown` engine event.
- Import UTF-16 spreadsheet files with a byte order mark, including tab-separated
  Unicode Text from Excel. The CSV wizard also recognizes a first line such as
  `sep=;` and skips it in both the preview and the import.

### Changed

- CastorDB now draws its window in software by default. It starts in about a
  tenth of a second and uses about 12 MiB of memory instead of about 200 MiB of
  GPU driver memory. Scrolling large results costs more CPU than on the GPU, so
  choose **Use GPU rendering** in the command palette (Ctrl/Cmd+Shift+P) and
  restart for smoother scrolling on large or 4K screens. Setting the
  `ICED_BACKEND` environment variable (`wgpu` or `tiny-skia`) still overrides
  the choice.
- The connection form's keychain option now reads **Remember passwords in the OS
  keychain**, as it also covers the SSH password or key passphrase.

### Fixed

- The find and replace bar splits into two rows in narrow windows, so its text
  fields and close button stay visible with the sidebar open.
- Compare schemas now matches SQL Server's `dbo` schema to SQLite `main`, the
  MySQL database and PostgreSQL `public`, instead of listing every table as
  added and removed.
- MySQL **Explain** now recognizes `INSERT`, `UPDATE` and `DELETE` statements preceded by leading SQL comments (`--` or `/* */`) instead of failing inside a read-only transaction.
- MySQL CSV import now drops a newly created table if starting or committing the import transaction fails.
- SQLite column listing now uses `pragma_table_xinfo` (excluding hidden internal columns), so generated columns appear consistently with the schema explorer.
- SQL Server multi-statement batches that return a result set and end with DML now preserve the DML affected-row count instead of overwriting it with `0`.
- Result export now joins its writer task and removes the partial output file when fetching a subsequent page fails.
- Guard closing a workspace when only one workspace remains so `Desktop::finish` cannot index out of bounds.
- Reopening a table from the explorer no longer overwrites a tab marked dirty; it opens a fresh preview tab instead.
- Filtering a numeric column with the `!=` (`Different`) operator and non-numeric input now keeps non-null numeric rows instead of hiding all of them.

## [0.4.0] - 2026-12-20

### Added

- Connect to MySQL 8 and MariaDB 10.6 or later from the connection form, a saved
  profile, a pasted `mysql://` or `mariadb://` URL or the command line. Browse,
  query, cancel, explain, edit the grid, import CSV, compare schemas and draw the
  schema diagram as on PostgreSQL. Read-only mode runs every session as a
  read-only transaction.
- Connect to SQL Server 2008 or later and Azure SQL Database with a SQL Server
  login, from the connection form, a saved profile, a pasted `sqlserver://` or
  `mssql://` URL or the command line. Browse schemas, query, cancel, explain
  with SHOWPLAN, edit the grid, import CSV, compare schemas and draw the schema
  diagram. Read-only mode lets one SELECT through, checked by the server, and
  rolls its transaction back.
- Find and replace in the SQL editor with Ctrl+H (Cmd+Option+F on macOS) or
  **Find and replace** in the command palette. Step through matches with a
  match counter, search case-sensitively, replace one match at a time or all
  of them in a single undoable step.

## [0.3.0] - 2026-12-20

### Added

- Label connections as Development, Staging or Production and choose a custom
  color per profile. Selecting Production enables read-only mode by default.
- Protect SQLite and PostgreSQL sessions against writes, including grid edits
  and CSV imports. Review potentially destructive SQL before running it on
  writable connections.
- Format SQL with **Format**, the command palette or Shift+Alt+F
  (Shift+Option+F on macOS): the selection, or the whole script without one.
  Clauses, joins, CTEs, CASE, subqueries and scripts are laid out with 2 or 4
  space indentation and UPPER or lower case keywords. Literals, comments and
  identifiers are kept as written, and nothing is sent to the database.
- Undo and redo editor changes with Ctrl/Cmd+Z and Ctrl+Y or Ctrl/Cmd+Shift+Z.
  A format is a single step.
- Arrange result columns: drag headers to reorder, pin columns to the left,
  hide and show them, and restore the original layout from the right-click
  menu. The layout is kept when a query is run again with the same columns.
- Select result cells with Shift+click and Ctrl/Cmd+click, including whole rows,
  and copy rectangular selections as tab-separated text that pastes into
  Excel and other spreadsheets, with or without headers.
- Right-click result cells, row numbers and headers for copy, inspect, profile
  and column layout actions.
- Compare visible table and column definitions across two connected workspaces.
  Filter additions, removals and changes, swap sides and export a JSON report.
- Inspect estimated SQLite and PostgreSQL query plans with **Explain**. Expand
  branches, distinguish index lookups from scans and return to existing results.
- Profile a result column from the inspector: rows analyzed, distinct values,
  NULL share, minimum, maximum and mean, and a chart of the most frequent values.
- Keep multiple database connections open in one window. Each workspace keeps
  its own query tabs, results and explorer while queries run in the background.
- Search commands, open tabs, tables and views from the command palette with
  Ctrl/Cmd+Shift+P. Jump straight to tables and views with Ctrl/Cmd+P.
- Explore SQLite and PostgreSQL foreign keys in a searchable schema diagram.
  Move tables, highlight links, pan, zoom and export the complete layout to SVG.
- Plot visible query results as bar, line, pie or scatter charts. Pick columns
  and colors, inspect values on hover and export the chart to PNG.
- Copy the selected result row with its column names as JSON, CSV or a
  Markdown table from the "Copy row as" menu next to "Copy selection".

### Changed

- Drag tables and pan the schema diagram with cached native drawing. Moving
  the pointer no longer rebuilds the entire diagram as an SVG.
- Row numbers stay visible while results scroll horizontally. Clicking a header
  sorts on release, so a header can also be dragged.
- Copying a whole row follows the displayed column order and skips hidden
  columns. **Copy row as** still copies every column.
- **Breaking (`castordb-core`):** exhaustive engine matches must handle
  `Request::Explain`, `Event::Explained` and `Request::ConnectReadOnly`.
  Exhaustive error matches must handle `DbError::ReadOnly`.
- **Breaking (`castordb-core`):** exhaustive engine matches must handle
  `Request::LoadSchema` and `Event::SchemaLoaded`.

## [0.2.0] - 2026-12-19

### Added

- Double-click a cell or row number to inspect its contents in a side panel. Switch
  between highlighted JSON and the original text. Drag header dividers to resize
  columns or double-click a divider to restore automatic widths.
- SQL editor suggestions for tables, columns, aliases, keywords, types and functions.
  Press Ctrl+Space to open suggestions, use the arrows to navigate, then Tab or Enter
  to insert. Escape dismisses the menu.
- Edit SQLite and PostgreSQL table previews with a primary key. Stage cell changes,
  inserts and deletions, undo pending edits and review the SQL before one atomic commit.
- Click a result header to cycle through ascending, descending and original order.
  Use Ctrl/Cmd+F to search all columns and apply a column filter. Explorer previews
  query the full table. Custom SQL results use loaded rows and keep the original export.
- A Home tab with shortcuts to SQLite, PostgreSQL, the sample database and new SQL tabs.
- Filter tables and views in the explorer. Toggle the sidebar with Ctrl/Cmd+B and the
  results panel with Ctrl/Cmd+J.
- Export results as JSON or JSON Lines as well as CSV. NULLs, numbers and booleans keep their
  JSON type, rows are streamed to disk, and the toolbar shows how many rows are written.
- Query history in the sidebar: each query run from the editor with its time, connection,
  duration, rows and status. Search it, show only favorites or failed queries, star the
  ones to keep, and open any of them in a new tab. History is saved in `history.toml` in
  your data directory. You can turn saving off or clear the history (favorites are kept).
  Passwords in `PASSWORD '...'`, `IDENTIFIED BY '...'`, `password=` connection strings and
  `user:password@` URLs are replaced with `***` before anything is stored.
- Open `.sql` files with Ctrl/Cmd+O or by dropping them on the window, and save them with
  Ctrl/Cmd+S or Ctrl/Cmd+Shift+S. Tabs show the file name, a dot marks unsaved changes,
  and closing a tab or window with unsaved changes asks whether to save them first.
- Import CSV files with a wizard: choose a file or drop it on the window, check a preview of the
  first 100 rows with the detected separator, header and column types, then create a new table
  or map the columns onto an existing one. The import runs in one transaction with a progress
  bar and a Cancel button; an error or a cancel rolls everything back. Works on SQLite and
  PostgreSQL (through `COPY`). Files must be UTF-8 text; any other encoding gets a message
  saying which line is affected and how to save the file.

### Changed

- Updated the dark workspace, connection form, tab strip and query toolbar. Results now
  use the available width, and the status bar shows the connection and cursor position.
- **Breaking (`castordb-core`):** `DatabaseDriver` implementors must add `apply_edits` and
  `import`. Exhaustive matches on the engine must handle `Request::ApplyEdits`,
  `Request::Import`, `Event::EditsApplied` and the `Event::Import*` events.

## [0.1.0] - 2026-12-18

First public version. Requires Rust 1.94 or newer to build from source.

### Added

- Connect to SQLite files (file picker, drag and drop onto the window, or command-line argument)
  and to PostgreSQL (form with host, port, database, user, password and SSL mode, or a
  `postgres://` URL), with clear network and authentication errors.
- Saved connections in `connections.toml`; passwords stored only in the OS keychain.
- "Open sample SQLite DB": a generated database with related tables and about 800 000 rows.
- Schema sidebar: tables and views; click to preview rows, expand to see columns and types.
- SQL editor with syntax highlighting, query tabs, Ctrl/Cmd+Enter to run the statement under the
  cursor or the selection, F5 to run the whole script.
- Real cancellation: the row stream stops, and PostgreSQL statements are cancelled on the server.
- Paged result grid (500-row blocks, only visible rows rendered), distinct NULL display, cell and
  row copy as tab-separated values, streaming CSV export.
- Status bar with row counts, affected rows and execution time.

[Unreleased]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/pcostabuxeda-crypto/castordb/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/pcostabuxeda-crypto/castordb/releases/tag/v0.1.0
