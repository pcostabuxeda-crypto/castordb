<h1 align="center">
  <img src="docs/assets/readme-banner.svg" alt="CastorDB — A desktop SQL client built in Rust" width="100%">
</h1>

<p align="center">
  <a href="#download"><b>Download</b></a>
  &nbsp;·&nbsp;
  <a href="#try-it"><b>Try it</b></a>
  &nbsp;·&nbsp;
  <a href="#features"><b>Features</b></a>
  &nbsp;·&nbsp;
  <a href="#shortcuts"><b>Shortcuts</b></a>
  &nbsp;·&nbsp;
  <a href="#build"><b>Build</b></a>
  &nbsp;·&nbsp;
  <a href="#contributing"><b>Contributing</b></a>
</p>

<p align="center">
  Browse SQLite, DuckDB, PostgreSQL, MySQL, SQL Server, ClickHouse, Oracle and Turso, run queries and export results on Windows, macOS and Linux.
</p>

<p align="center">
  <a href="https://github.com/pcostabuxeda-crypto/castordb/actions/workflows/ci.yml"><img src="https://github.com/pcostabuxeda-crypto/castordb/actions/workflows/ci.yml/badge.svg?branch=develop" alt="CI on develop"></a>
  &nbsp;
  <a href="https://castordb.dev">castordb.dev</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/pcostabuxeda-crypto/castordb/releases/tag/v0.7.0">v0.7.0 release notes</a>
  &nbsp;·&nbsp;
  <a href="LICENSE">MIT license</a>
</p>

## Download

**CastorDB v0.7.0** is an early desktop release. Try the sample database first. SQL runs
against the connected database and can change or delete data.

| Download | Start CastorDB |
| --- | --- |
| [Windows x64](https://github.com/pcostabuxeda-crypto/castordb/releases/download/v0.7.0/castordb-v0.7.0-windows-x86_64.zip) | Extract the ZIP and open `castordb.exe`. |
| [Linux x64](https://github.com/pcostabuxeda-crypto/castordb/releases/download/v0.7.0/castordb-v0.7.0-linux-x86_64.tar.gz) | Extract the archive and run `./castordb` inside the folder. Built on Ubuntu 22.04. |
| [macOS Apple Silicon](https://github.com/pcostabuxeda-crypto/castordb/releases/download/v0.7.0/castordb-v0.7.0-macos-arm64.zip) · [macOS Intel](https://github.com/pcostabuxeda-crypto/castordb/releases/download/v0.7.0/castordb-v0.7.0-macos-x86_64.zip) | Extract the ZIP and move `CastorDB.app` to Applications. |

On X11, install `libxkbcommon-x11-0` on Ubuntu or Debian if your desktop lacks it.
Compare the archive's SHA-256 with [SHA256SUMS](https://github.com/pcostabuxeda-crypto/castordb/releases/download/v0.7.0/SHA256SUMS).
Windows builds are unsigned and macOS builds are ad hoc signed without notarization.
If your system blocks the app, [build from source](#build).
See the [code signing policy](CODE_SIGNING.md).

### Uninstall

CastorDB has no installer. Close it, then delete the extracted folder, or `CastorDB.app` on macOS.

To remove your data too, delete these folders. They hold saved connections, settings, query
history, snippets, recovered sessions and the sample database.

| System | Folders |
| --- | --- |
| Windows | `%APPDATA%\CastorDB` |
| macOS | `~/Library/Application Support/CastorDB` |
| Linux | `~/.config/castordb` and `~/.local/share/castordb` |

Saved passwords, auth tokens and the session recovery key stay in Windows Credential Manager, macOS
Keychain or Secret Service. Search there for `castordb` and delete the entries you find.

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

Remove `LIMIT 5` and run the query again. Pick CSV, JSON, JSON Lines, Excel or Parquet and choose **Export** to save the full inventory.

Unexpected result? [Report what you saw](https://github.com/pcostabuxeda-crypto/castordb/issues/new?template=bug_report.yml)
with your OS and the step that failed. Please use sample data only.

## Performance

Each card is one app opening the same 1,000,000-row SQLite file on one Windows 11 machine
(Ryzen 7 5800X, 32 GB RAM). Each measure keeps its colour across cards, and lower is better.

![Startup time, private memory, working set and size on disk of CastorDB, DBeaver, Beekeeper Studio, DB Browser for SQLite and HeidiSQL](docs/assets/benchmarks.svg)

Startup is the time until the app shows its window. Beekeeper Studio, an Electron app,
shows its window before its content has loaded. Memory is read 10 seconds later and adds
up every process of the app. See [docs/benchmarks.md](docs/benchmarks.md) to reproduce
these numbers and read the raw data.

CastorDB draws its window in software, which keeps memory low but uses more CPU while
you scroll large results. On a large or 4K screen, choose **Use GPU rendering** in the
command palette (Ctrl/Cmd+Shift+P) and restart. The GPU renderer uses about 210 MiB of
memory on the same machine.

### Compared with other clients

| | CastorDB | DBeaver CE | Beekeeper Studio | TablePlus | DataGrip |
| --- | --- | --- | --- | --- | --- |
| License | MIT, open source | Apache 2.0, open source | Community Edition GPLv3, paid editions | Proprietary, limited free tier | Proprietary, free for non-commercial use |
| Built with | Rust, Iced | Java, Eclipse | Electron | Native | Java, IntelliJ Platform |
| Startup | 0.12 s¹ | 4.44 s | 0.61 s | Not measured | Not measured |
| Private memory | 12 MiB¹ | 501 MiB | 1,068 MiB | Not measured | Not measured |
| Size on disk | 83 MiB | 197 MiB | 1,193 MiB | Not measured | Not measured |
| Linux | Yes | Yes | Yes | Yes | Yes |

Measured as in the cards above with DBeaver 26.3.0 CE and Beekeeper Studio 6.3.5. TablePlus
and DataGrip were not installed for the run. Licenses were checked in December 2026 and may
change.

¹ The table shows the software renderer, the default since v0.5.0.
In the [GPU benchmark](docs/benchmarks.md#results), development build `7fc4428` had a
median startup time of 0.76 s and used 211 MiB of private memory.

## Features

- **Connect.** Drop a SQLite or DuckDB file onto the window or use the file picker. For PostgreSQL,
  MySQL, MariaDB, SQL Server, [ClickHouse](#clickhouse), [Oracle Database](#oracle-database) and
  [Turso or libSQL](#turso-and-libsql), paste a URL or enter the host, port, database, user, password and SSL mode.
  The next release adds [SQL Server](#sql-server) named instances and Windows authentication.
- **[Query files with DuckDB](docs/assets/workspace-duckdb.png)**. Choose **Start DuckDB in memory** on Home.
  Drop a Parquet or JSON file to prepare a preview, then review the SQL and click **Run**.
  You can also run `SELECT * FROM read_csv_auto('sales.csv') LIMIT 100;` or
  `SELECT * FROM 'sales.parquet' LIMIT 100;`. Outside the file explorer, dropping a CSV or Excel file opens the import wizard.
  Use absolute paths for files outside the working directory. Only run trusted SQL and open
  trusted files. [DuckDB can access local files](https://duckdb.org/docs/current/operations_manual/securing_duckdb/overview).
  The engine includes Parquet and JSON support and disables automatic extension downloads.
  In-memory tables disappear on disconnect. Run statements that share temporary tables in one
  script or [in a transaction](#transactions), as each submission gets its own connection.
- **Query history.** Open **History** in the sidebar to see what you ran, where, how long it
  took, how many rows it returned and whether it failed. Search it, star favorites and reopen any
  query in a new tab. You can turn off local storage. Common password patterns are masked, but other sensitive SQL values may remain.
- **[Query parameters](#query-parameters)**. Write `:name` in a query and fill in the value each time you run it.
- **[SQL snippets](#sql-snippets)**. Save queries in folders, search your
  library and fill in reusable templates with **Ctrl/Cmd+Shift+K**.
- **[Session restore](#session-restore)**. Recover SQL tabs and unsaved drafts
  across workspaces after a restart or unexpected exit.
- **Work with SQL files.** Open a `.sql` file with **Ctrl/Cmd+O** or drop it onto the window.
  Save with **Ctrl/Cmd+S**. A dot on the tab marks unsaved changes, and closing the tab or window asks
  before discarding them. Line endings are kept.
- **Save connections.** CastorDB keeps profiles in `connections.toml` in your config directory.
  Saved passwords go to Windows Credential Manager, macOS Keychain or Secret Service on Linux.
- **[Organize and share connections](#organize-and-share-connections)**. Group
  connections in folders and take them to another computer in a file without passwords.
- **[Active queries](#active-queries)**. See what the server is running and stop a query that
  takes too long or blocks others.
- **[Users and permissions](#users-and-permissions)**. In the next release, see the users and roles
  of the server and what each one can do on every table.
- **[Table sizes](#table-sizes)**. In the next release, see which tables take the most space and which
  indexes no query reads.
- **[Check the server's certificate](#encryption-and-certificates)**. Refuse a server that is not
  the one you asked for, with the system's certificates or your own CA.
- **[Connect through SSH](#ssh-tunnels)**. Reach a database server behind a bastion
  host with a password or a private key.
- **Explore the schema.** Click a table or view to preview rows. Expand it to see
  column names and types.
- **[Find a value](#find-a-value)**. Look for an email or a code in every table and
  column at once.
- **[Create and modify tables](#create-and-modify-tables)**. Fill in a form with columns, types,
  keys and indexes, and see the SQL before it runs.
- **[Add test data](#add-test-data)**. Fill a table with invented rows that look real, to
  try queries with volume.
- **[Back up to a SQL file](#back-up-to-a-sql-file)**. Save the tables you choose, with their
  rows, in one file that creates them again.
- **[Functions and procedures](#functions-and-procedures)**. See the ones in your
  database and open their code to change it.
- **[Table menu](#table-menu)**. In the next release, right-click a table to open it, copy its name,
  rename it, empty it or drop it.
- **[See a table's structure](#table-structure)**. Right-click a table or view and choose **Structure** for its keys, indexes,
  triggers and SQL definition.
- **[Compare rows](#compare-rows)**. Find the rows that are missing, extra or
  changed between two tables, even in different engines.
- **[Copy tables](#copy-tables)**. Copy tables with their rows from one
  connection to another, even to a different engine.
- **Run SQL.** Each tab has its own editor, syntax highlighting and results. Run a selection,
  a single statement or a script. Each query of a script shows
  [its own result](#several-results). The status bar shows elapsed time and row counts.
  Cancelling stops the row stream and requests server-side cancellation on
  PostgreSQL, MySQL, SQL Server, ClickHouse, Oracle and libSQL.
- **[Transactions](#transactions)**. Run changes, look at the result and then commit them or
  roll them back.
- **Browse results.** The grid fetches blocks of 500 rows as you scroll and renders only visible
  cells. A tinted background and italics distinguish `NULL` from text.
- **Copy or export.** Click a cell or a row number to select it. Copied rows paste into
  spreadsheets as tab-separated values. **Export** streams the remaining pages to disk as CSV, JSON,
  JSON Lines, Excel (`.xlsx`) or Parquet, in batches so memory stays flat. Choose **Cancel** or press Esc
  to stop an export: the file you picked is left as it was.
  - **Excel** keeps numbers, booleans and empty `NULL` cells, with a bold, frozen and filtered header row.
    Past Excel's 1,048,576 rows the export continues on new sheets (`Results 2`, …). Text that starts
    with `=`, `+`, `-` or `@` stays text and never runs as a formula. Excel cannot hold integers beyond
    ±2^53 or cells longer than 32,767 characters: those integers stay text, and longer text is cut
    (the status bar says how many cells).
  - **Parquet** gives each column one type (integer, float, boolean, text or binary) from the first rows
    that have values, compressed with Snappy. Dates and decimals stay text, as in the grid. A column
    that changes type later stops the export with a message: export it as CSV or JSON instead.
  - **INSERT** writes a `.sql` file for the engine you pick, even another
    one. See [Rows as INSERT statements](#rows-as-insert-statements).
- **Import files.** Choose **Import file** in the tab bar to load a CSV, Excel, OpenDocument, JSON or Parquet
  file into a table of any engine. You can also drop a `.csv`, `.tsv` or workbook on the window. A JSON or Parquet
  file dropped on DuckDB opens as a query; on the other engines it opens the import.
  CastorDB previews the first 100 rows and detects each column's type, which you can change.
  Create a new table or match the file columns to an existing one.
  The whole file goes in one transaction: if a value does not fit, or you cancel, nothing is imported.
  - **CSV**: CastorDB detects the separator and the header row.
    Use UTF-8 or UTF-16 with a byte order mark (Excel's **Unicode Text**). Pick `.txt` files through
    **Import file**. A first line such as `sep=;` sets the separator and stays out of the data.
    Quoted values can contain separators, quotes and line breaks.
  - **Excel and OpenDocument** (`.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods`): choose the sheet. Blank cells become
    `NULL` and formulas give their last saved result. The sheet is read whole into memory.
  - **JSON and Parquet**: column names and types come from the file. Lists and objects are stored as JSON text,
    and times with a zone are converted to UTC. JSON can be one list of objects or one object per line.

Version 0.7.0 does not support SSH agents or jump chains, client certificates or plugins.

### Explore data files with DuckDB

1. Choose **Start DuckDB in memory** or open a writable DuckDB database. Select
   **Explore data files** in the sidebar or the command palette.
2. Use **Add files** to choose one or more local Parquet, CSV, JSON or JSON Lines files,
   or drop them into the explorer. The preview shows up to 50 rows and 24 columns.
3. Open **Columns & statistics** to select columns. **Analyze full file** runs DuckDB's
   `SUMMARIZE` on all rows, including those outside the preview. It reports null percentages,
   estimated distinct counts, minimums, maximums and means where available. Use **Cancel**
   to stop a long scan.
4. Choose **Open in SQL editor** to review the generated query in a new tab. It starts with
   a 1,000-row limit. Edit the SQL or click **Run** when ready.

**Combine files.** Tick two or more files of the same format and choose **Combine**.
CastorDB lines up their columns by name with DuckDB's `union_by_name`, so column order can
differ and a column missing from a file shows NULL for its rows. **Differences between files**
lists those columns and the ones with different types, with the type DuckDB reads them as.
Types that cannot be mixed, such as a number and a nested Parquet struct, stop the preview and
name the column. Tick **Add a column with the source file name** to add `source_file`: it holds
the full path when two files share a name, and becomes `source_file_2` if the data already has
that column. The preview takes rows from the first 10 files.

![Two CSV files combined by column name, with their differences and source file column](docs/assets/workspace-files-combined.png)

The file list stays in the current workspace until disconnect. Removing a file from the list
leaves it on disk. Preview and analysis queries stay out of query history. Queries you run in
the editor follow your normal history settings and may include local paths.

![DuckDB file explorer with column statistics and generated SQL](docs/assets/workspace-files.png)

### Workspace

The [Home tab](docs/assets/workspace-home.png) opens SQLite, DuckDB, PostgreSQL, MySQL, SQL Server, the sample database
or a new SQL tab. Filter tables and views in the explorer, toggle the
sidebar with **Ctrl/Cmd+B** and show or hide results with **Ctrl/Cmd+J**.

![SQL editor and product query results in the sample database](docs/assets/workspace-query.png)

**Search and filter results.** Open `products` in the explorer and press
**Ctrl/Cmd+F**. Choose `stock`, select `<`, enter `10` and press **Apply**. Click
[`price` to sort the matching products](docs/assets/workspace-filter.png). Click again for
descending order and once more to remove sorting. **Clear** resets the search, filter and sort.

Explorer previews search the full table and show the generated SQL in the editor.
For custom SQL, filtering and sorting use only loaded rows so your script never runs
again automatically. **Load more** adds rows to that view. Export uses the original query.

**Inspect results.** Double-click a cell to open the
[data inspector](docs/assets/workspace-inspector.png). Double-click a row number to see
all fields vertically, then click a field to read its full value. **Raw** shows the
original JSON and **Copy** always copies the original value. Large or deeply nested
documents open as plain text. Drag a header divider to resize a column, or double-click
the divider to restore automatic widths.

**Edit a table preview.** Open a table with a primary key, from any engine except ClickHouse, in the
explorer and choose **Edit data**. Double-click a cell to open the [row editor](docs/assets/workspace-edit.png).
Use **Add row** or **Delete row** to stage inserts or deletions. **Revert** resets a field
and **Undo** reverses a pending row change. On inserts, **Default** leaves the column out
of the statement. **Empty** writes an empty string and **NULL** writes a database null.

Choose [**Review SQL**](docs/assets/workspace-review.png) to inspect the statements, then
**Commit changes** to apply them in one transaction. If a row has changed since you loaded
it, the batch rolls back. Exit and reload the table to see the latest data. Views and
custom SQL results are read-only, as are existing primary keys, binary and multiline cells.

### Session restore

On **Home**, turn on **Restore SQL tabs and drafts on startup**, or search the command
palette for **Enable session restore**. It is off by default. When you quit with unsaved
changes, choose **Keep drafts and quit** or **Review tabs** to save or discard them individually.
Turning the option off deletes the recovery copy and leaves your SQL files open.

CastorDB checks for changes every three seconds and saves again on exit. On the next
normal launch, workspaces reopen disconnected with the same tab order, active tab, cursor
positions and sidebar state. SQL files reload from disk. If a file changed or disappeared,
its unsaved draft opens separately. No queries run automatically. Launching with a database
file or URL on the command line leaves the saved session alone.

The local recovery file (`session.bin`, up to 16 MiB) is encrypted with a key stored in
the OS keychain. Connection settings and results stay out of the copy. Drafts that match
common password or URL patterns are skipped. Detection cannot identify every secret,
so keep sensitive values out of the editor. Save important work to a file, especially
if the keychain is unavailable or CastorDB reports a recovery error.

![Session restore enabled on the Home tab](docs/assets/workspace-session.png)

### SQL snippets

Open **SQL snippets** in the sidebar, the command palette or with **Ctrl/Cmd+Shift+K**.
Choose **New** to write a template or **From editor** to start with the selection
or the whole query. Give it a name, an optional description and a folder. Search
matches these fields and the SQL itself. The built-in examples cover all five
drivers. Choose **Save a copy** to customize one.

Try **Count rows by category** with the sample SQLite database. Enter `category`
for `column` and `products` for `table`. Use **Tab** or **Shift+Tab** to move
between inputs. Review the preview, then press **Enter**
in the last field or click **Insert into editor**. This replaces the selection
or inserts at the cursor. **Ctrl/Cmd+Z** undoes the insertion in one step.
From Home, insertion opens a new tab. You choose when to run the SQL.

Use `{{name}}` anywhere in a template. Variable names are case-sensitive and use
letters A–Z, digits and underscores. Repeating a name reuses its value. Substitution
is literal, so include quotes where needed and review SQL from other people carefully.
Filled values stay out of the library, though running the query can add them to history.

Saved snippets live in plain text in `snippets.json` in the CastorDB data directory,
shared by all workspaces. Keep credentials and sensitive data out of snippets.
**Export JSON** includes only your saved snippets. **Import JSON** skips identical
copies and stops the entire import if a name in the same folder has different content.

![SQL snippet library showing variables and a query preview](docs/assets/workspace-snippets.png)

### Query parameters

Write `:name` where a value goes and CastorDB asks for it when you
choose **Run**, **Run all** or **Explain**.

```sql
SELECT * FROM orders
WHERE customer_id = :customer AND (:status IS NULL OR status = :status);
```

Numbers are sent as numbers and anything else as text. Choose **Text** for digits that
belong to a text column, such as a phone number, or **NULL** for no value. Leave out the
quotes: CastorDB adds them for the connected database, so a value cannot change the
rest of the query. Each parameter holds one value, not a list or a table name; use a
[snippet](#sql-snippets) for those.

Values stay filled in until you close the workspace. The editor and query history keep
the query as written, without the values, although a database error saved in history
can quote one.

Strings, comments, quoted names and casts such as `x::int` are left alone. For a
PostgreSQL or DuckDB slice that starts with a colon, add a space: `items[: n]`.
Other placeholders, such as `?`, `$1` and `@name`, are sent unchanged.

![A query with three parameters and the panel that asks for their values](docs/assets/workspace-parameters.png)

### Find and replace

Press **Ctrl+H** (**Cmd+Option+F** on macOS) or run **Find and replace** from the
command palette. A bar opens above the editor with the selected text as the search.
Matches are highlighted in the editor and the selected one is shown in orange.
Typing jumps to the first match, **Enter** or **Next** moves to the following one, and
the bar counts the matches. **Aa** makes the search case-sensitive, and **ab** matches
whole words only, so `id` skips `customer_id`. To search part of a script, select it
before opening the bar and turn on **In selection**: moving between matches keeps that
block, and **Replace all** changes only what lies inside it.
**Replace** changes the selected match and moves on, and **Replace all** changes every
match in one step that **Ctrl+Z** undoes. Press **Esc** to close the bar.

### SQL formatter

Choose **Format** in the editor toolbar, run **Format SQL** from the command
palette or press **Shift+Alt+F** (**Shift+Option+F** on macOS). With text
selected, only the selection is formatted. Otherwise the whole script is.
Clauses, joins, CTEs, `CASE` branches, subqueries and column lists move onto
indented lines, and each statement of a script gets its own block. The
options button next to **Format** sets the indentation to 2 or 4 spaces and
reserved words to UPPER or lower case. CastorDB remembers the choice.

The formatter only changes whitespace and the case of keywords. Strings,
comments, quoted and bracketed names, PostgreSQL dollar quotes, casts and
JSON operators are kept exactly as written. Formatting is a single
**Ctrl+Z** step, and nothing is sent to the database.

![A query with a CTE, joins and a CASE expression after formatting, with the formatter options open](docs/assets/workspace-formatter.png)

### Several results

A script with more than one query shows a tab for each result under the
editor. Each one keeps its own filters, sorting and selection, and **Export**, **Chart** and the copy
options use the one on screen. If a statement fails, its error opens in a last tab and the
results before it stay.

![A script with three results, each in its own tab](docs/assets/workspace-results.png)

The last result loads more rows as you scroll. The others keep up to 10,000 rows each and 100,000 in
total, because the next statement can only run once they are read. If a result has
more, the status bar says so: run its statement alone to see or export all of it. Up to 50
results get a tab.

### Result grid layout and selection

Drag a column header onto another to move it, or click it to sort. Right-click a
header or cell to **Pin column**, which keeps it on the left beside the row
numbers while the other columns scroll. Use **Hide** to remove a column from
view. A button to show hidden columns appears in the results toolbar, and the
context menu lists each hidden column. **Restore original layout** brings back
the query's column order and automatic widths. The layout stays in place when
you run a query again with the same columns.

Click a cell, then **Shift+click** another to select the rectangle between them.
**Ctrl+click** (**Cmd+click** on macOS) adds more cells or ranges. Shift and Ctrl also work
on row numbers to select whole rows. **Ctrl+C** copies the selection as
tab-separated rows in the displayed column order, ready to paste into Excel,
LibreOffice or Google Sheets. Cells between separate ranges stay empty so
values keep their positions. Right-click and choose **Copy with headers** to
include column names.

In the next release, the keyboard does the same. Press **F6** to go from the editor to the results,
move with the arrows and hold **Shift** to select a range. **Enter** opens the value of the cell.

**Copy selection as** copies one rectangular range as
CSV, JSON, Markdown or INSERT, with the visible rows and columns in their displayed
order; separate ranges are refused so no unselected cell is copied. The same
menu offers **Copy row as**, **Inspect** and **Profile column**.

Select two or more cells to see the
[selection bar](docs/assets/workspace-selection-stats.png). **Count** shows
non-NULL values and **NULL** shows missing values. **Sum**, **Average**, **Min**
and **Max** use finite numbers only. For mixed selections, **Numbers** tells
you how many values went into the calculation. Decimal and floating-point
results are approximate. CastorDB uses the filtered rows and visible columns
in their displayed order, counts overlaps once and runs no extra query.

![Pinned id and customer columns, a hidden column, a rectangular selection and the result context menu](docs/assets/workspace-grid.png)

### Rows as INSERT statements

Copy or export rows as SQL that puts them into another database.

- **Copy.** Right-click the grid and choose **INSERT** next to **Copy selection as** or **Copy
  row as**. The SQL is for the engine you are connected to.
- **Export.** Pick **INSERT** and the engine of the other database beside **Export**. The file
  holds every row, with up to 500 rows per statement, or one for Oracle.

Rows from a table preview keep the table's name. For your own query, a copy says `my_table`, and
an exported file uses its own name: `orders.sql` fills `orders`. The table must already exist
with the same columns; [Table structure](#table-structure) shows the SQL that creates it.

- Values keep every digit, line break and byte. Dates, decimals and arrays go as text, which the
  same engine reads back; another engine may need changes.
- SQL Server files turn `IDENTITY_INSERT` on and off when the table needs it. Oracle files start
  by setting the date formats of the session.
- Generated columns, and the `GENERATED ALWAYS` keys of PostgreSQL and Oracle, do not accept values. Leave those
  columns out: name the others in a `SELECT`, or select only their cells.
- Nothing is wrapped in a transaction. Add `BEGIN` and `COMMIT` if you want all rows or none.

![The grid menu with INSERT, and an INSERT export for PostgreSQL](docs/assets/workspace-insert.png)

### Table menu

This will be part of the next release. Right-click a table or view in the explorer:

- **Open** shows its rows and **Structure** its keys, indexes and SQL.
- **Copy name** copies it with its schema.
- **Rename or modify** opens the form of [Create and modify tables](#create-and-modify-tables).
- **Empty table** deletes every row and keeps the table. **Drop table** and **Drop view** delete it.

Empty and drop show the SQL and the environment of the connection, and wait for you to confirm.
They do not run inside an open transaction: commit it or roll it back first. CastorDB never
adds `CASCADE`: if another table needs the rows, you see the error of the server and nothing changes. SQLite and libSQL
do delete the rows that point to them with `ON DELETE CASCADE`, and the question says so.
Read-only connections only offer the first three options.

![The menu of a table in the explorer](docs/assets/workspace-table-menu.png)

### Table structure

Right-click a table or view in the explorer, or expand it, and choose
**Structure** to see its keys, indexes and triggers beside the SQL that creates it. The command palette offers **Show table structure** for the
table you are previewing. Select part of the SQL or choose **Copy SQL** to take all of it.

SQLite, libSQL, DuckDB, MySQL and ClickHouse return the definition they keep. PostgreSQL and SQL Server do not keep
one for tables, and Oracle only gives it to writable sessions, so CastorDB writes it from the catalog and says so below the SQL. That version
leaves out comments, permissions and options such as storage parameters, so use the engine's own
tools for backups. Unique keys are listed with the keys. The other indexes have their own section.

![The keys, indexes and SQL definition of order_items in the sample database](docs/assets/workspace-structure.png)

### Functions and procedures

Open **Functions and procedures** in the explorer to list the
ones in your database. The filter above the list finds them by name. Click one to open its code in a new
query tab, change it and click **Run**. Nothing changes on the server until then.

| Engine | What the list has |
| --- | --- |
| PostgreSQL | Functions and procedures, without aggregates or those of extensions |
| MySQL and MariaDB | Functions and procedures of the current database |
| SQL Server | Functions and procedures written in T-SQL |
| Oracle | Functions, procedures and packages, with the body of a package apart |
| ClickHouse | Functions created with SQL |
| DuckDB | Macros. Their code does not show the default values of parameters, so add them again before you run it |

SQLite and libSQL cannot store functions. For SQL Server, change `CREATE` to `ALTER` or
`CREATE OR ALTER` before you run the code of one that exists. For ClickHouse, change it to
`CREATE OR REPLACE`. MySQL has no way to replace one, so drop it first.
If the server does not show the code, it is encrypted or your user needs another permission.

### Find a value

Click **Find a value** in the explorer to see which tables and columns have a text, such as
an email or an order code. CastorDB counts the matching rows of each column. Click
a column to open those rows in a new tab, and **Find a value** again to go back to the results.

The search ignores case and also finds the text inside longer values, numbers and dates, written as
the server writes them. It skips views and binary columns. It reads every table whole, one at a time,
so it takes a while in a big database: **Stop** or **Esc** cancels it and keeps what it found. Tables that
you cannot read are listed with their error. End an open transaction first.

![The tables and columns of the sample database that have a text](docs/assets/workspace-value-search.png)

### Create and modify tables

Click **+** next to **Explorer** to create a table, or open the **Structure** of one and
click **Modify**. Write the name and type of each column, or choose a common type, and add defaults, a primary
key, foreign keys and indexes. The SQL is always in view below and nothing runs until you click the button.
Dropping a column shows what is lost. Read-only connections have no form.

If something fails, nothing changes, except on Oracle and ClickHouse, which keep the statements before the one
that failed. Each engine changes what it can change without copying the table:

| | SQLite, libSQL | DuckDB | PostgreSQL, MySQL, SQL Server, Oracle | ClickHouse |
| --- | --- | --- | --- | --- |
| Rename the table and its columns, add and drop columns | Yes | Yes | Yes | Yes |
| Change a type, allow or refuse `NULL` | No | Yes | Yes | Type only |
| Add indexes | Yes | Yes | Yes | No |
| Add a primary key to a table without one | No | Yes | Yes | No |
| Add a foreign key | To new columns | No | Yes | No |
| Drop keys | No | No | Yes | No |

A foreign key has one column and points to a primary key of one column. The default of an existing column
does not change here. DuckDB refuses most changes to a table with indexes or foreign keys.

![Creating a table in the sample database](docs/assets/workspace-table-form.png)

### Add test data

Open the **Structure** of a table and click **Test data** to add up to 1,000,000 invented
rows to it. CastorDB chooses what to write in each column from its name and type: names, emails, cities,
dates, prices and so on, with a few examples of each. Choose something else for a column, or leave it to the
database, and click **Add rows**.

- Foreign keys point to rows of the other table (the first 10,000), so fill that one first.
- Primary keys and unique columns do not repeat. Numbers go on from the highest one.
- Values fit the length of their column, and enum columns get one of their values.
- One in ten values is `NULL` where the column allows it.
- Checks and triggers are not read. If a value breaks a check, the database refuses it and CastorDB
  shows why: choose something else for that column.

All the rows go in one transaction, so if something fails or you stop it, none is added. ClickHouse has no
transactions and keeps the rows already sent. Emails, web addresses and phone numbers belong to no one.
Read-only connections cannot add rows.

![Invented rows for the customers of the sample database](docs/assets/workspace-test-data.png)

### Back up to a SQL file

Click **Back up** in the explorer, choose the tables and views, and save them as one `.sql`
file with their structure and rows. It works on every engine, also on read-only connections. You can close
the view while it runs: a message tells you when it ends. If it fails or you stop it, no file is
written and an existing one stays as it was.

To restore it, run the file in an empty database of the same engine, with its own client (`psql`, `mysql`,
`sqlcmd`, `sqlite3`…) or, if it is not very big, by opening it in CastorDB and clicking **Run all**.

The file has tables, rows, primary and foreign keys, checks, indexes, triggers and views, and counters go on
from the last number. It does not have users, permissions, functions, procedures or events. For PostgreSQL it does
include enum types and the functions that triggers use, but no other custom types or separate sequences.
Materialized views of ClickHouse come back without the rows they had. Tables are read
one after another, so changes made meanwhile can leave them out of step: for a busy or very large
database, use the backup tool of its server.

![Backing up the sample database](docs/assets/workspace-backup.png)

### Table sizes

In the next release, click **Table sizes** in the explorer to see how much space each table and its indexes
take, the largest first.

![Tables of a PostgreSQL database by size, with their data, indexes and rows](docs/assets/workspace-table-sizes.png)

**Unused indexes** lists the ones that no query has read since the server began to count, and says
when that was. They take space and make each write slower. Keys and unique indexes are left out, because
the data needs them. CastorDB only shows the list: it drops nothing. Before you drop one, think of the reports that run once
a month and of the replicas, which count on their own.

| Engine | Sizes | Unused indexes |
| --- | --- | --- |
| PostgreSQL | Data, indexes and estimated rows | Yes |
| MySQL, MariaDB | Estimates, updated once a day in MySQL 8 | Yes, without their size. MariaDB needs `performance_schema` on |
| SQL Server | Data, indexes and rows | Yes, with the `VIEW SERVER STATE` permission |
| Oracle | Your own tables | Yes, with `SELECT_CATALOG_ROLE`. Oracle samples their use, so a rarely used one can appear |
| ClickHouse | Compressed data and rows | No |
| SQLite, Turso, libSQL | Data and indexes. It reads the whole file | No |
| DuckDB | Data and estimated rows, once saved to the file | No |

### Active queries

Click **Active queries** in the explorer to see what a PostgreSQL, MySQL,
MariaDB, SQL Server, ClickHouse or Oracle server is running now: who runs each query, from which program,
for how long and, where the server says so, what blocks it. The longest come first and the list
updates every two seconds.

**Stop** asks first, then tells the server to cancel that query. CastorDB checks that the same
query is still running, because servers reuse their ids. In SQL Server this ends the whole session
and rolls back its transaction; the others keep the connection open. Read-only connections can look
but not stop anything.

What you see depends on your user:

| Server | To see everyone's queries |
|---|---|
| PostgreSQL 10 or later | the `pg_monitor` role; otherwise only yours |
| MySQL and MariaDB | the `PROCESS` privilege; otherwise only yours |
| SQL Server | `VIEW SERVER STATE`; without it you see an error |
| ClickHouse | access to `system.processes`; only the server you are connected to |
| Oracle | the `SELECT_CATALOG_ROLE` role; without it you see an error. Stopping needs `ALTER SYSTEM` and Oracle 18c or later |

![Four active queries on a PostgreSQL server, two of them blocked](docs/assets/workspace-active-queries.png)

### Users and permissions

This will be part of the next release. Click **Users and permissions** in the explorer to see who can
do what on a PostgreSQL, MySQL, MariaDB, SQL Server, Oracle or ClickHouse server:

- The left side lists the users and roles, with a filter. It starts with the user of the connection.
- The right side says, for each table, whether the chosen one can read, insert, update, delete,
  alter and so on. **some columns** means that it can, but not on the whole table.
- Permissions that come from a role, from the roles of that role or from everybody (`PUBLIC`)
  count too. In SQL Server and ClickHouse, so do the ones that were taken away.

This view changes nothing, and it never reads passwords or their hashes. To see everybody, the
account of the connection may need more permissions, and the view says so when it does:

| Server | It needs |
|---|---|
| PostgreSQL | Nothing else |
| MySQL, MariaDB | `SELECT` on the `mysql` database |
| SQL Server | `VIEW DEFINITION` on the database |
| Oracle | `SELECT_CATALOG_ROLE` |
| ClickHouse | `SHOW ACCESS` and `SELECT` on `system.*` |

It does not show row policies, permissions on functions or on the whole server, nor the
`partial_revokes` of MySQL. SQLite, Turso and DuckDB have no users, so the button is not there.

![What the user of a reporting tool can do on each table of a PostgreSQL database](docs/assets/workspace-permissions.png)

### Transactions

By default every run is saved at once. To decide later, click **Begin transaction**
in the tab bar or find it in the command palette. From then on, every tab of that connection runs in the same
transaction: you see your changes and other users do not. **Commit** saves them and **Roll back** undoes
them. Disconnecting, or closing the workspace or the window, asks for one of the two first. If the
connection is lost, the server rolls back.

If a run fails or you cancel it, only that run is undone. Some engines behave differently, and a bar above
the editor says so when it happens:

| Engine | Difference |
|---|---|
| DuckDB | Any error, or cancelling a run that may write, ends the transaction and undoes all of it |
| MySQL, MariaDB and Oracle | `CREATE`, `ALTER`, `DROP` and other definitions commit what came before |
| SQL Server | Some errors, such as a deadlock, end the whole transaction |
| SQLite | Beginning closes the results that are still loading rows |
| ClickHouse, Turso and libSQL | Not available |

A transaction runs one query at a time, so a new run closes the previous result: the rows already loaded stay,
but to see more you run it again. Grid edits and file imports have their own transaction
and wait until you end yours. Read-only connections have nothing to commit. An open transaction
can block other users, so do not leave one waiting.

![A new customer inside an open transaction, with Commit and Roll back](docs/assets/workspace-transaction.png)

### Follow a foreign key

Open a table from the explorer, right-click a value in a
foreign key column and choose **Open referenced row**. The row it points to
opens in a new tab with its own filter; **Clear** shows the whole table. To try
it with the sample database, open `order_items` and right-click a `product_id`.

Composite keys filter by every column of the key, and PostgreSQL and SQL Server
keys can lead to another schema. When any part of the key is NULL there is no
row to open, so the entry is disabled. It does not appear in the results of your
own queries, where a column may not come from the table. MySQL keys that point
to another database are not followed. After changing keys, refresh the tables.

![The result grid menu of order_items with Open referenced row leading to products](docs/assets/workspace-foreign-key.png)

### Visual query plans

Select one statement or put the cursor inside it and choose **Explain** beside
**Run**. For example, try this query on the sample database.

```sql
SELECT c.name, c.country,
       (SELECT COUNT(*) FROM orders o
        WHERE o.customer_id = c.id) AS orders
FROM customers c
WHERE c.country = 'Ireland'
ORDER BY orders DESC
LIMIT 10;
```

Expand a branch to see its child operations. Teal keys mark index access.
Orange tables mark scans, which can be a good choice for small tables.
PostgreSQL, MySQL, SQL Server and Oracle also show estimated row counts and costs in planner units.
Press **Esc** or **Close plan** to return to the previous results.

CastorDB requests an estimated plan without running the statement. It uses
`EXPLAIN QUERY PLAN` on SQLite and libSQL, `EXPLAIN (FORMAT JSON)` on DuckDB and PostgreSQL,
`EXPLAIN FORMAT=JSON` on MySQL, `SET SHOWPLAN_ALL ON` on SQL Server,
`EXPLAIN json = 1, indexes = 1` on ClickHouse and `EXPLAIN PLAN` on Oracle.
Select a single `SELECT`, `WITH`, `VALUES`, `INSERT`, `UPDATE` or `DELETE` statement
without adding your own `EXPLAIN` options.

![A customer scan and an indexed lookup of orders in the sample database](docs/assets/workspace-plan.png)

### Column profile

Select a cell, open the inspector and choose **Profile column** to summarize that
column. The panel shows how many rows were analyzed, distinct values, the share of
NULLs and a completeness bar. It also charts the eight most frequent values with
counts and percentages, and adds minimum, maximum and mean for numbers, or minimum,
maximum and mean length for text. Numbers stored as text, like PostgreSQL `numeric`,
count as numbers.

The profile uses the rows loaded in the grid, after any search or filter, and says
when more rows are available. Use **Load more** to include them. Click a cell in
another column to profile it instead, or choose **Value** to go back to the cell.

![Order value bands profiled in the inspector: 500 rows, 8 distinct values and 20% NULL](docs/assets/workspace-profile.png)

### Multiple connections

With a database connected, click **+** beside **Connections** in the explorer.
Open another database or choose a saved profile in the new workspace. Use the
**Workspaces** bar to switch between databases or choose **New connection** to
add another one. Each workspace keeps its own tabs, results and table filter.
Queries keep running when you switch. Saved connections and query history are shared.

The **×** beside the active workspace closes just that connection. A dot marks
unsaved SQL. CastorDB asks about those tabs before closing a workspace or the window.

![Store and warehouse connections with a stock query open in the warehouse workspace](docs/assets/workspace-connections.png)

### Organize and share connections

Write a name in **Folder** when you save a connection and it
appears under that folder in the explorer. Click a folder to close or open it. Connections without
a folder stay at the top.

The arrows beside **Connections** import and export the saved ones as a `.toml` file. Use it to change
computer or to give your team the same list.

- **No passwords.** The file has the name, folder, server, port, database, user, SSH server, colors and
  file paths, so share it only with people who can know them. Everyone types their own
  passwords and confirms the SSH server's key again.
- **Nothing is replaced.** Import adds the connections you do not have yet and leaves yours as they are.
- **Check the paths.** Database files, certificates and private keys may be in another place on the other computer.

### SQL Server

Choose **SQL Server** and enter the host, TCP port (1433 by default), database and SQL Server
login. Existing profiles keep using their saved login and port.

In the next release, you can also enter `db.example.com\REPORTS` in **Host or host\instance**.
The port field disappears while an instance name is present. In a URL, use
`sqlserver://app@db.example.com%5CREPORTS/sales` or `mssql://app@db.example.com\REPORTS/sales`.
Quote the URL in a shell that interprets backslashes.

CastorDB asks SQL Server Browser on UDP port 1434 for the instance's TCP port. If the service
does not respond or you use an [SSH tunnel](#ssh-tunnels), remove `\REPORTS` and enter the
instance's TCP port instead, for example `sqlserver://app@db.example.com:50211/sales`.

On Windows, choose **Use my Windows account** in the [connection form](docs/assets/workspace-sqlserver-login.png)
to sign in as the current Windows user. The server must grant that account access. CastorDB
saves the login choice without a database password. SSH credentials remain separate.
On Linux and macOS, use a SQL Server login.

### ClickHouse

Choose **ClickHouse** in the connection form or paste a
`clickhouse://user@host/database` URL.
CastorDB uses the HTTP interface: port 8123, or 8443 with TLS as on ClickHouse Cloud. With
**prefer** it tries TLS first and uses plain HTTP if the port does not offer it; choose
**verify-full** when the server is not on your own network ([Encryption and
certificates](#encryption-and-certificates)). The native ports 9000 and 9440 do not work here.

Some things differ from the other engines, because ClickHouse has no transactions and
several rows can share a primary key:

- Table previews are read-only. To change data, write the SQL in the editor.
- A file import into a new table removes the table again if a value does not fit. In an
  existing table, rows are added in steps of about 16 MB and the earlier steps stay. The
  error says how many rows were added.
- A script runs in one session, so `SET`, `USE` and temporary tables work for the rest of
  that script but not for the next one.
- Query plans cover `SELECT` and show how much each index leaves to read, without estimated
  rows or costs.

In read-only mode the server itself refuses writes, with its `readonly` setting. Accounts
that are already read-only can connect too. CastorDB is tested with ClickHouse 25.8 and 26.12.

![Page views per hour from a ClickHouse table with a million rows](docs/assets/workspace-clickhouse.png)

### Oracle Database

Choose **Oracle** in the connection form or paste an
`oracle://user@host:1521/service` URL. No Oracle
client is needed. Enter the service name, such as `FREEPDB1`; SIDs, `tnsnames.ora` aliases and
wallets are not supported. **prefer** tries TLS first and goes on without it if the port does not
offer it. Oracle usually has a separate port for TLS, often 2484. Choose **verify-full** when the
server is not on your own network ([Encryption and certificates](#encryption-and-certificates)).

- A script runs in one transaction, committed at the end. An error or a cancellation undoes it,
  except that Oracle commits by itself at every `CREATE`, `ALTER` or `DROP`.
- End a PL/SQL block, or a `CREATE` of a procedure, function, package, trigger or type, with a line
  that holds only `/`, as in SQL*Plus. The last one in a script does not need it. The output of
  `DBMS_OUTPUT` is not shown.
- Names without quotes are uppercase to Oracle, and an empty text is `NULL`.
- Dates show as `2026-01-31 13:45:00`, and you can write them that way in SQL. Times with a time zone
  show in UTC.
- Columns of type `XMLTYPE` cannot be shown; use `XMLSERIALIZE(CONTENT doc AS CLOB)`.
- Read-only connections use read-only transactions. From version 23 on, the server also refuses
  every write of the session. Before that, a function that commits on its own
  (`PRAGMA AUTONOMOUS_TRANSACTION`) can still write, so use an account without write permissions
  when it matters.

CastorDB is tested with Oracle Database 23.26 Free.

![A PL/SQL function and a query that uses it in an Oracle schema](docs/assets/workspace-oracle.png)

### Turso and libSQL

Choose **Turso / libSQL** in the connection form or paste a
`libsql://name-org.turso.io` URL. Get the URL and a
token from the Turso dashboard, or with `turso db show NAME --url` and
`turso db tokens create NAME`, and enter the token as **Auth token**. A URL with
`?authToken=TOKEN` fills in both. CastorDB keeps the token like a password, only in the OS
keychain.

The connection starts with **verify-full** ([Encryption and
certificates](#encryption-and-certificates)). For `sqld` or `turso dev` on your own computer,
paste its `http://127.0.0.1:8080` address, which turns SSL off.

- The SQL is SQLite's. A script runs statement by statement in one session, so a `BEGIN` lasts
  until `COMMIT` or the end of the script. As in a local file, what ran before an error stays
  unless you opened a transaction.
- Grid edits and file imports run in one transaction. The server ends a transaction that keeps
  other writers waiting for a few seconds; CastorDB then reports it and nothing is saved.
- The protocol cannot carry infinite numbers. They show as `±Infinity`, and a file import refuses
  them.
- `ATTACH`, `VACUUM` and some `PRAGMA` statements are refused by the server.
- Read-only connections ask the server whether a statement writes before running it. Use a
  read-only token (`turso db tokens create NAME --read-only`) when it matters.

CastorDB is tested with libSQL server 0.24.

![A trigger that watches the stock and the alerts it wrote in a libSQL database](docs/assets/workspace-libsql.png)

### Encryption and certificates

**SSL** in the connection form decides how CastorDB protects the connection to a server:

| Mode | Encrypts | Checks the server |
|---|---|---|
| `disable` | No | No |
| `prefer` (default, except for libSQL) | If the server offers it | No |
| `require` | Always | No |
| `verify-full` (default for libSQL) | Always | Yes |

Without a check, someone who controls the network can pretend to be your server and read your
password. Choose **verify-full** to refuse a certificate that has expired,
was issued for another host or comes from an unknown authority.

CastorDB trusts the authorities your operating system trusts, which covers most hosted
databases. If your provider or company signs its own certificates, also choose its CA
certificate, a file in PEM format. In a URL, write `?sslmode=verify-full&sslrootcert=/path/ca.pem`.
`verify-ca`, and `require` with `sslrootcert`, also become `verify-full`. Client certificates are
not supported.

![A PostgreSQL connection that checks the certificate against a company CA](docs/assets/workspace-certificates.png)

### SSH tunnels

For a database that only accepts connections from inside its network, open **SSH Tunnel** below
the PostgreSQL, MySQL, SQL Server, ClickHouse, Oracle or libSQL fields and check **Connect through an SSH server**. Enter the
SSH host, port (22 by default) and user, then choose **Password** or **Private key**. Keys can be
OpenSSH, PEM or PKCS#8 files, such as `~/.ssh/id_ed25519`; enter a passphrase only for encrypted
keys. SSH agents and jump chains are not supported. **Host** and **Port** above stay the database
address as the SSH server sees it, for example `localhost` or `db.internal`. With **verify-full**,
the certificate must name that host.

CastorDB checks the server's host key against `~/.ssh/known_hosts`. When the host is not listed,
the first connection stops and shows the key's `SHA256:` fingerprint. Compare it with the one
the server administrator gives you (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`), then
click **Trust and connect**. Save the connection to remember the key. CastorDB refuses a server
whose key no longer matches `known_hosts` or the saved fingerprint.

With **Remember passwords in the OS keychain**, the SSH password or key passphrase is stored
next to the database password, never in `connections.toml`. Each workspace opens its own
tunnel on a random port of `127.0.0.1` and closes it on disconnect or when the workspace closes.
Other programs running as you could use that port while it is open, as with `ssh -L`.

### Connection safety

Open **Connection settings** in the sidebar. Choose **Development**, **Staging**
or **Production** and optionally enter a hex color such as `#87BBFF`. Selecting
**Production** checks **Read only** automatically. Save the profile to reuse the
settings. Click **Connect** to apply them. The sidebar and status bar show the
live environment and access mode even while you edit the form.

In read-only mode, run one `SELECT`, `WITH` or `VALUES` statement at a time.
DuckDB, PostgreSQL, MySQL and ClickHouse also accept `SHOW` and `TABLE`. Browsing and exports stay available.
DuckDB requires an existing file in read-only mode and disables external file access.
CastorDB disables grid edits and file imports, opens SQLite files read-only with
[`query_only`](https://www.sqlite.org/pragma.html#pragma_query_only) enabled and
runs PostgreSQL and MySQL queries in [read-only transactions](https://www.postgresql.org/docs/17/sql-set-transaction.html).
SQL Server has no read-only session, so CastorDB asks the server to compile the
query first, runs it only if it is a single `SELECT` and rolls its transaction back.

On writable connections, the editor asks before running SQL containing operations
such as `DELETE`, `UPDATE`, `DROP` or `TRUNCATE`. Cancel with **Esc**. This warning
checks the submitted SQL and cannot predict side effects inside database functions.
Use a restricted database role for production access. Opening a file or URL directly
uses the default Development settings, so connect through the saved profile to
reuse its protections.

![Production connection in read-only mode with sample products](docs/assets/workspace-safety.png)

### Compare schemas

Connect two workspaces and choose **Compare or copy** in the top bar. Pick a **Baseline** and a **Target**. Green additions exist only in the target. Red
removals exist only in the baseline. Orange changes show both definitions.
Use **Swap** to reverse the comparison and **Refresh** to read both schemas again.

Search by table or column name, or select a change category. **Export JSON**
saves all differences, including those hidden by filters. The report includes
database names and schema metadata. Review it before sharing.

The summary counts added, removed and changed tables and columns.
A changed table has column differences. Columns inside added or removed tables are
not counted. **Export Markdown** saves all differences. Search or pick a category to
show **Export filtered**, which saves only the matches, also as Markdown.

The comparison only reads metadata visible to each connection. Permissions
can affect the results. It checks tables, columns, declared types, nullability,
primary key membership and visible foreign key column pairs. It skips data,
views, indexes, defaults, constraint names and key order. A whole table added
or removed counts once. When comparing engines, SQLite and DuckDB `main`, the MySQL or ClickHouse
database and SQL Server `dbo` map to PostgreSQL `public` and types keep their native names.
The schema of an Oracle user does too.

**SQL to match baseline** writes a script that gives the target the tables, columns,
types, primary keys and foreign keys of the baseline. It opens in a new tab of the target, so you can check it,
and nothing changes until you run it. Between databases of the same engine, new tables also get
their defaults, indexes, checks and triggers. Between different engines, types are converted and a wider type
stays as it is. What would delete data, such as `DROP TABLE` and `DROP COLUMN`, is written as comments
at the end, for you to decide. The script starts with a list of what it leaves to you. SQLite, for example,
cannot change the type of a column. MySQL, Oracle and ClickHouse keep the changes made before an error, and the
others undo them all.

![A read-only comparison of the live and preview schemas for a sample store](docs/assets/workspace-compare.png)

### Compare rows

Find the rows that differ between two tables.

Connect two workspaces, choose **Compare or copy** and open **Rows**. Pick a table on each side;
the one with the same name is chosen for you. Rows pair up by the primary key. Select
other columns under **Match rows by** when there is none or the keys differ. They must
identify a single row. **Compare rows** then counts the equal, added, removed and changed
rows, and shows the old and new value of each change.

The tables can be in different engines. Columns pair up by name, and those found on
one side only are listed and skipped. Numbers, dates and UUIDs are equal when only
their format differs, such as `1.50` and `1.5`. Oracle stores empty text as `NULL`, so it
differs from empty text in another engine.

Nothing is written. Both tables are read in full, so a large table on a busy server
has a cost; **Stop** cancels both queries. The first 500 rows of each kind are listed,
and the counts include all. Up to ten million rows can be waiting for their partner at
once. The two tables are read at the same time but not in one transaction, so rows
that change meanwhile can appear as differences.

**SQL to match baseline** writes the `DELETE`, `UPDATE` and `INSERT`
statements that give the target the rows of the baseline. They open in a new tab of the target, so you can
check them, and nothing changes until you run them. Choose **Added**, **Removed** or
**Changed** first to write only that part, or **Swap** to go the other way. A script changes up to
10,000 rows, in one transaction. Automatic columns are left to the server. ClickHouse
targets only get the missing rows.

![Changed, removed and added products between the live and preview stores](docs/assets/workspace-compare-rows.png)

### Copy tables

Copy tables with their rows from one connection to another, for example from
MySQL to PostgreSQL.

Connect two workspaces, choose **Compare or copy** and open **Copy tables**. Pick the connection
to copy **From** and the one to copy **To**, tick the tables and choose **Copy**. A table
that is not there yet is created with its columns, primary key and foreign keys. A table that
is already there, with the same column names, gets the rows added to the ones it has.

Each column gets the closest type of the other engine, and the same type when both are the same
engine. Types that the other engine does not have, such as arrays, become text. A value that
does not fit is an error, never a rounded or shortened value. To choose the types
yourself, create the table in the target first.

Each table is copied whole or not at all, and one that fails does not stop the others. **Stop**
keeps the tables that were already complete. ClickHouse has no transactions, so a table that
was already there can keep some of the rows. The tables are read one after another, so do not
change them meanwhile.

Defaults, automatic numbers, checks, triggers and indexes other than the primary key are not
copied, and foreign keys do nothing on delete. The view says which foreign keys stay behind, such as
those that point to a table that is not copied. ClickHouse has no foreign keys, and
a table copied from it gets no primary key, because its rows can repeat it. Oracle
stores empty text as `NULL`. SQLite and libSQL keep dates as text, and only the first 15 digits
of numbers with decimals are safe there, so longer ones are an error.

![Choosing which tables of the live store to copy to the preview store](docs/assets/workspace-copy-tables.png)

### Schema diagram

Open **Schema diagram** in Explorer with any connection.
Click a card to highlight its foreign keys. Drag cards to
rearrange them, drag the background to pan, and scroll to zoom. The minimap in
the bottom-right corner shows every table and the visible area: click or drag
it to move around, or fold it away. It starts folded with up to
nine tables, so it does not cover them. **Export SVG** saves the full layout,
including tables outside the viewport, without the minimap or search highlights. The diagram
contains schema names and column metadata, so review it before sharing.

The search box finds tables by name. It also finds columns, in
upper or lower case. Each matching table is listed once with the column that matches,
and `+2` means two more columns do. Choose a result, or press **Enter** for the first
one, to center its table and highlight the matching columns. Clearing the search
removes the highlight and leaves the view as it is.

![Sample database with the orders table and its relationships highlighted](docs/assets/workspace-diagram.png)

![A search for customer_id lists the orders table and highlights the column in its card](docs/assets/workspace-diagram-search.png)

## Light and dark themes

Choose **Dark**, **Light** or **System** at the bottom of the home page, or
search for `theme` in the command palette. The change applies at once and CastorDB remembers it.
**System** follows the operating system while the app is open. Charts and diagrams are exported with the colors you see.

![Query results in the light theme](docs/assets/workspace-light.png)

## Zoom

Press **Ctrl/Cmd and +** or **Ctrl/Cmd and -** to make everything in the window larger or
smaller, from 80% to 200%, and **Ctrl/Cmd+0** to go back to 100%. The home page has the same
buttons. CastorDB remembers the size. Large sizes need a large window: text can be cut off in a small one.

## Shortcuts

Use **Commands** in the tab bar or press **Ctrl+Shift+P** to
[search the workspace](docs/assets/workspace-commands.png). Filter by commands,
tables and views, or open tabs. Type part of a name, use **↑** and **↓** to
choose a match, then press **Enter** to open it or **Esc** to return.

Try **Ctrl+P** in the sample database and type `ordit` to find `order_items`.
Searching uses the loaded catalog. Opening a table or view runs its usual preview.
Switching to an open tab preserves the current results.

Type `SELECT * FROM products AS p WHERE p.` in the sample database
to see [column suggestions and types](docs/assets/workspace-autocomplete.png).
Press **Ctrl+Space** to request suggestions, use **↑** and **↓** to navigate,
**Tab** or **Enter** to insert, and **Esc** to dismiss. Suggestions use schema
metadata without executing the SQL in the editor.

CastorDB also completes CTEs. In a `WITH` query, try typing `i.` after `SELECT` in the last line below to see
[the columns of a common table expression](docs/assets/workspace-cte-completion.png).
The editor suggests CTE names after `FROM` and `JOIN`. It reads declared column
lists, simple column references and `AS` aliases. Give expressions an alias to
include them in suggestions. The editor does not expand `SELECT *` inside a CTE.

```sql
WITH inventory AS (
    SELECT category, SUM(stock) AS units
    FROM products
    GROUP BY category
)
SELECT i.units FROM inventory AS i;
```

To edit a block of SQL, select any part of the lines or leave the cursor on a single
line. Search for [line commands](docs/assets/workspace-line-actions.png) in the palette
to comment, move or duplicate them. Each command is one undo step. A selection that
ends at the start of the next line leaves that line alone.

On macOS, use **Cmd** in place of **Ctrl** and **Option** in place of **Alt**.

| Action | Keys |
| --- | --- |
| Search commands, tabs and database objects | **Ctrl+Shift+P** |
| Zoom in / out / back to 100% | **Ctrl and +** / **Ctrl and -** / **Ctrl+0** |
| Open SQL snippets | **Ctrl+Shift+K** |
| Find a table or view | **Ctrl+P** |
| Open or close a query tab | **Ctrl+T** / **Ctrl+W** |
| Open a `.sql` file | **Ctrl+O** |
| Save the tab / save it under a new name | **Ctrl+S** / **Ctrl+Shift+S** |
| Run the selection or the statement at the cursor | **Ctrl+Enter** |
| Run the entire script | **F5** or **Ctrl+Shift+Enter** |
| Format the selection or the whole script | **Shift+Alt+F** (**Shift+Option+F** on macOS) |
| Toggle SQL line comments | **Ctrl+/** |
| Move lines up or down | **Alt+↑** / **Alt+↓** |
| Duplicate lines above or below | **Shift+Alt+↑** / **Shift+Alt+↓** |
| Undo / redo in the editor | **Ctrl+Z** / **Ctrl+Y** or **Ctrl+Shift+Z** |
| Find and replace in the editor | **Ctrl+H** (**Cmd+Option+F** on macOS) |
| Cancel a running query | **Esc** |
| Go between the editor and the results | **F6** |
| Move through the results | **Arrows**, **Page Up**, **Page Down**, **Home**, **End** |
| Go to the first or last loaded cell | **Ctrl+Home** / **Ctrl+End** |
| Extend the result selection | **Shift** with any of those keys |
| Open or close the selected value | **Enter** |
| Copy the selected cells, rows or ranges | **Ctrl+C** |
| Go to the next or previous field of a form | **Tab** / **Shift+Tab** |
| Extend or add to the result selection | **Shift+click** / **Ctrl+click** |
| Close the result context menu | **Esc** |

## Result charts

Try this query in the sample database, then choose **Chart** in the results toolbar.

```sql
SELECT category, SUM(stock) AS units, ROUND(AVG(price), 2) AS avg_price
FROM products
WHERE price < 65
GROUP BY category
ORDER BY units DESC;
```

Choose **Bars**, **Line**, **Pie** or **Scatter**, pick X and Y, and hover to see values.
**Export PNG** saves a 1440 × 810 image. **Table** or Esc returns to the original results.

Charts use loaded rows in grid order after filtering, without rerunning SQL. Bars use the
first 50 rows, lines and scatter plots the first 1,000. Non-numeric measures are skipped.
Scatter needs numeric X values. Pie charts require a fully loaded result with up to 12
visible rows, non-negative values and a positive sum. Group categories in SQL first.

![Units in stock by category in the sample database](docs/assets/workspace-charts.png)

## Build

Install stable Rust 1.94 or newer and C/C++ build tools for bundled SQLite and DuckDB.
The first build compiles DuckDB, including Parquet and JSON. On machines with limited
memory, use `cargo build -j 2`. To try unreleased features, build the feature branch
instead of the release tag below.

| Platform | Build tools |
| --- | --- |
| Windows | Visual Studio Build Tools with **Desktop development with C++** |
| macOS | Xcode Command Line Tools |
| Ubuntu / Debian | `build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-0 libwayland-dev libx11-dev libxcursor-dev libxi-dev libxrandr-dev libdbus-1-dev` |

```sh
git clone --branch v0.7.0 https://github.com/pcostabuxeda-crypto/castordb.git
cd castordb
cargo run --release --locked -p castordb-ui
```

The executable is in `target/release/`. You can also launch it with a SQLite file, a DuckDB file (`.duckdb` or `.ddb`), `:memory:` or a
PostgreSQL, MySQL, SQL Server, ClickHouse, Oracle or libSQL URL, for example `castordb shop.db` or
`castordb sqlserver://sa@localhost/shop`.

## Contributing

- **Test the app.** Try [the sample query](#try-it), copy a row into a spreadsheet and
  check whether the exported CSV includes all 500 products.
- **Suggest an improvement.** [Describe your workflow](https://github.com/pcostabuxeda-crypto/castordb/issues/new?template=feature_request.yml)
  and what would make it easier.
- **Write code or docs.** See [your first contribution](CONTRIBUTING.md#your-first-contribution)
  for small tasks, fork setup and a focused test command.

Start from `develop` for contributions. [CONTRIBUTING.md](CONTRIBUTING.md) covers Git Flow,
Conventional Commits, pull requests and the [quality gates](CONTRIBUTING.md#quality-gates).
See the [changelog](CHANGELOG.md) for release history. Everyone taking part follows the
[Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately as described in
[SECURITY.md](SECURITY.md), never in a public issue. [ACCESSIBILITY.md](ACCESSIBILITY.md) lists
what works with assistive technology, known limitations and how to report a barrier.

- [castordb-core](crates/core) contains the SQL drivers, query engine, CSV/JSON/Excel/Parquet/INSERT export and file import.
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
      driver/sqlite/catalog.rs  SQLite catalog queries, shared with libSQL
      driver/duckdb.rs     DuckDB driver and local file support
      driver/postgres.rs   PostgreSQL driver
      driver/mysql.rs      MySQL and MariaDB driver
      driver/sqlserver.rs  SQL Server driver (TDS via tiberius)
      driver/clickhouse.rs ClickHouse driver (HTTP interface via hyper)
      driver/oracle.rs     Oracle driver (oracledb) and the relay that cancels its calls
      driver/libsql.rs     libSQL driver for Turso and sqld (Hrana over HTTP)
      driver/http.rs       HTTP connections of the ClickHouse and libSQL drivers
      driver/ssh.rs        SSH tunnels (russh) and the driver that closes them
      driver/tls.rs        CA files and rejected certificates
      query.rs             QueryCursor (paged, cancellable) + generic row pump
      export.rs            streaming CSV, JSON, JSON Lines, Excel, Parquet and INSERT export
      diff.rs              rows that differ between two tables
      insert.rs            rows as INSERT statements for each engine
      import.rs            preview and transactional import of CSV, Excel, JSON and Parquet
      sample.rs            generated sample SQLite database
      activity.rs          queries running on the server
      structure.rs         keys, indexes, triggers and SQL definition of a table
      sql.rs               dependency-free SQL lexer and statement splitter
      params.rs            `:name` query parameters, quoted for each engine
      engine.rs            Request/Event channels used by front-ends
    tests/sqlite.rs        end-to-end tests (SQLite)
    tests/import.rs        file import into SQLite: types, mapping, rollback
    tests/postgres.rs      end-to-end tests (PostgreSQL, opt-in)
    tests/mysql.rs         end-to-end tests (MySQL and MariaDB, opt-in)
    tests/sqlserver.rs     end-to-end tests (SQL Server, opt-in)
    tests/clickhouse.rs    end-to-end tests (ClickHouse, opt-in)
    tests/oracle.rs        end-to-end tests (Oracle, opt-in)
    tests/libsql.rs        end-to-end tests (libSQL, opt-in)
    tests/ssh.rs           SSH tunnels against an in-process SSH server
    tests/tls.rs           certificate checks against in-process servers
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
      import_wizard.rs     file import wizard: preview, types, mapping, progress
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

MySQL tests skip when `CASTORDB_MYSQL_URL` is unset. They also run against MariaDB:

```sh
docker run -d --name castordb-mysql -e MYSQL_ROOT_PASSWORD=castordb -e MYSQL_DATABASE=castordb_test \
    -p 127.0.0.1:53306:3306 mysql:8
CASTORDB_MYSQL_URL=mysql://root:castordb@127.0.0.1:53306/castordb_test cargo test --workspace --locked
```

SQL Server tests skip when `CASTORDB_MSSQL_URL` is unset:

```sh
docker run -d --name castordb-mssql -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Castor_db1 \
    -p 127.0.0.1:51433:1433 mcr.microsoft.com/mssql/server:2022-latest
CASTORDB_MSSQL_URL=sqlserver://sa:Castor_db1@127.0.0.1:51433/master cargo test --workspace --locked
```

ClickHouse tests skip when `CASTORDB_CLICKHOUSE_URL` is unset:

```sh
docker run -d --name castordb-clickhouse -e CLICKHOUSE_PASSWORD=castordb \
    -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1 \
    -p 127.0.0.1:18123:8123 clickhouse/clickhouse-server:25.8
CASTORDB_CLICKHOUSE_URL=clickhouse://default:castordb@127.0.0.1:18123/default cargo test --workspace --locked
```

Oracle tests skip when `CASTORDB_ORACLE_URL` is unset:

```sh
docker run -d --name castordb-oracle -e ORACLE_PWD=castordb -p 127.0.0.1:11521:1521 \
    container-registry.oracle.com/database/free:latest-lite
CASTORDB_ORACLE_URL=oracle://system:castordb@127.0.0.1:11521/FREEPDB1 cargo test --workspace --locked
```

Most libSQL tests skip when `CASTORDB_LIBSQL_URL` is unset. They drop every table of that database:

```sh
docker run -d --name castordb-libsql -p 127.0.0.1:18080:8080 \
    ghcr.io/tursodatabase/libsql-server:latest
CASTORDB_LIBSQL_URL=http://127.0.0.1:18080 cargo test --workspace --locked
```

SSH tunnel tests start their own SSH server and need no setup. With `CASTORDB_PG_URL` set,
they also run PostgreSQL through a tunnel.

The optional keychain test uses your real OS credential store. Run it explicitly with
`cargo test -p castordb-ui -- --ignored`.
