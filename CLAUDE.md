# CastorDB: instructions for Claude Code

Lightweight desktop SQL client in pure Rust (Iced + tokio + sqlx) for SQLite, PostgreSQL, MySQL/MariaDB, SQL Server, ClickHouse, Oracle and Turso/libSQL.
`CONTRIBUTING.md` is the source of truth for the workflow; this file is the short version plus
what an assistant needs to know. Answer contributors in their own language; everything written
into the repository (code, comments, docs, commits, UI text) is in English.

## Architecture (do not break)

- `crates/core` (`castordb-core`): drivers (`driver/`), paged and cancellable cursors (`query.rs`),
  the channel-based `engine.rs`, CSV export, SQL lexer (`sql.rs`), sample database (`sample.rs`).
  No GUI dependencies.
- `crates/ui` (`castordb-ui`, binary `castordb`): Iced 0.14 front-end. It talks to the core only
  through `engine::Request` / `engine::Event`. Never block the UI thread: blocking work (files,
  keychain) runs via `profiles::run_blocking` or another task.
- No `unwrap()`/`expect()` in connection, introspection, execution, cancellation or CSV export code.
- Passwords never reach logs, `Debug`, files or on-screen URLs; saved ones live only in the OS keychain.
- Dependency versions are declared once in the root `Cargo.toml` (`[workspace.dependencies]`).

## Commands

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                       # server tests skip without CASTORDB_PG_URL/MYSQL_URL/MSSQL_URL/CLICKHOUSE_URL/ORACLE_URL/LIBSQL_URL
cargo run -p castordb-ui                     # the app (castordb <file.db> or <postgres://...> also work)
```

PostgreSQL tests need a server; see "Quality gates" in `CONTRIBUTING.md`
(`CASTORDB_PG_URL=postgres://postgres:castordb@127.0.0.1:55432/castordb_test`).

## Git flow rules (mandatory)

- Never commit on `main` or `develop`. Before changing files, check the current branch; if it is
  `main` or `develop`, create the right branch first:
  - from `develop`: `feature/<topic>`, `bugfix/<topic>`, `chore/<topic>`, `docs/<topic>`
  - from `develop`: `release/vX.Y.Z` (only when a maintainer asks for a release)
  - from `main`: `hotfix/vX.Y.Z` (only for an urgent fix of a released version)
- Commit messages follow Conventional Commits: `type(scope): imperative summary` (see
  `CONTRIBUTING.md` for types and scopes). One logical change per commit.
- Before every commit run fmt, clippy (`-D warnings`) and the tests; do not commit red code.
- Add a `CHANGELOG.md` entry under `## [Unreleased]` for user-visible changes.
- Pull requests: feature/bugfix/chore/docs → `develop` (squash); release/hotfix → `main`
  (merge commit + annotated tag `vX.Y.Z`), then back-merge `main` → `develop`.
- **Ask the user before** pushing, opening or merging a pull request, creating or pushing tags,
  or deleting branches. Never force-push, never push to `main` directly, never `git reset --hard`
  shared history.

Procedures are available as skills: `/feature`, `/release`, `/hotfix` (in `.claude/skills/`).
