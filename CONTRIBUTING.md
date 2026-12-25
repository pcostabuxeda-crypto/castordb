# Contributing to CastorDB

Thanks for helping! This guide is the single source of truth for how we work: branches, commits,
pull requests, releases and hotfixes. Claude Code and Codex follow the same rules as contributors.

- [Your first contribution](#your-first-contribution)
- [Branching model](#branching-model)
- [Day-to-day workflow](#day-to-day-workflow)
- [Commit messages](#commit-messages)
- [Pull requests and reviews](#pull-requests-and-reviews)
- [Quality gates](#quality-gates)
- [Versioning and changelog](#versioning-and-changelog)
- [Releases](#releases)
- [Hotfixes](#hotfixes)
- [Code guidelines](#code-guidelines)
- [Repository settings (maintainers)](#repository-settings-maintainers)
- [Working with Claude Code](#working-with-claude-code)
- [Working with Codex](#working-with-codex)

---

## Your first contribution

You can help without a Rust toolchain. Try the [sample database](README.md#try-it) and
[search existing issues](https://github.com/pcostabuxeda-crypto/castordb/issues) before opening
a report. Include the OS, processor, CastorDB version and the shortest steps to reproduce it.
Use synthetic data and remove credentials, connection URLs and personal information.
Report security problems privately as described in [SECURITY.md](SECURITY.md). By taking part
you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

For a first patch, pick a small task and describe your approach in an issue to avoid duplicate work.
Here are three starting points.

- **Docs** — add a sample query for the `order_totals` view with the expected output.
- **Tests** — extend [the SQLite tests](crates/core/tests/sqlite.rs) with a CSV round trip for
  embedded quotes, commas and newlines.
- **UI** — test copying a row containing a `NULL` and a tab in [the grid](crates/ui/src/grid.rs).

Fork the project on GitHub, then replace `YOUR-USERNAME` with your account name.

```sh
git clone https://github.com/YOUR-USERNAME/castordb.git
cd castordb
git remote add upstream https://github.com/pcostabuxeda-crypto/castordb.git
git fetch upstream
git switch -c docs/order-totals upstream/develop --no-track
cargo test -p castordb-core --test sqlite --locked
```

Choose a [branch name](#branch-names) that fits your change. Run the [quality gates](#quality-gates)
before committing. Push the branch to your fork with `git push -u origin HEAD` and open a PR
against `pcostabuxeda-crypto/castordb:develop`. Explain what you tried and which checks you ran.
In the workflow below, contributors using forks should fetch project changes from `upstream`.

## Branching model

We use **Git Flow** with two long-lived branches and short-lived supporting branches.

| Branch | Purpose | Created from | Merges into | Lifetime |
|---|---|---|---|---|
| `main` | What users run. Every commit on it is a tagged release. | — | — | permanent |
| `develop` | Integration of finished work for the next release. Default branch for PRs. | `main` | `release/*` | permanent |
| `feature/<topic>` | New functionality. | `develop` | `develop` | until merged |
| `bugfix/<topic>` | Non-urgent fix of something not yet released, or that can wait for the next release. | `develop` | `develop` | until merged |
| `chore/<topic>` | Tooling, CI, dependencies, refactors without behaviour change. | `develop` | `develop` | until merged |
| `docs/<topic>` | Documentation only. | `develop` | `develop` | until merged |
| `release/vX.Y.Z` | Stabilise a release: version bump, changelog, last fixes. **No new features.** | `develop` | `main` **and** `develop` | days |
| `hotfix/vX.Y.Z` | Urgent fix of a released version. | `main` | `main` **and** `develop` | hours |

```
main      ──●────────────────────────●───────────●──────────
            │ v0.1.0                 │ v0.2.0    │ v0.2.1
hotfix      │                        │       ●───┤
            │                        │      ╱    ╲
release     │               ●───●────┤     ╱      ╲
            │              ╱         ╲    ╱        ╲
develop   ──●──●──────●───●───────────●──●──────────●──────
               ╲     ╱ ╲     ╱
feature         ●───●   ●───●
```

### Rules

- **Never commit directly to `main` or `develop`.** Every change arrives through a pull request.
- `main` only receives merges from `release/*` and `hotfix/*`, and each of those merges is tagged.
- After a release or hotfix lands on `main`, it is merged back into `develop` so no fix is lost.
- Keep supporting branches short-lived (ideally less than a week). Rebase on `develop` while you work
  if it moved; never rewrite history that others have pulled.
- Delete a branch once its pull request is merged.

### Branch names

`<type>/<short-kebab-description>`, optionally prefixed by the issue number:

```
feature/42-csv-export        bugfix/null-cell-copy        chore/upgrade-iced-0.15
docs/postgres-setup          release/v0.2.0               hotfix/v0.2.1
```

Lowercase, words separated by `-`, no spaces or personal names.

---

## Day-to-day workflow

```sh
# 1. Start from an up-to-date develop
git switch develop
git pull --ff-only
git switch -c feature/42-csv-export

# 2. Work in small, focused commits (see "Commit messages")
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 3. Keep the branch current with develop
git fetch origin
git rebase origin/develop          # only while the branch is yours alone

# 4. Publish and open a pull request into develop
git push -u origin feature/42-csv-export
gh pr create --base develop --fill
```

When the pull request is approved and green, it is **squash-merged** into `develop`, and the
branch is deleted.

---

## Commit messages

We follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/):

```
<type>(<scope>): <summary in the imperative, lower case, no final period>

<body: what and why, wrapped at 72 columns>

<footer: BREAKING CHANGE: ..., Refs #42, Co-Authored-By: ...>
```

| Type | Use for |
|---|---|
| `feat` | A user-visible feature |
| `fix` | A bug fix |
| `perf` | A performance improvement |
| `refactor` | Code change with no behaviour change |
| `test` | Tests only |
| `docs` | Documentation only |
| `build` | Cargo manifests, dependencies, build profiles |
| `ci` | CI configuration |
| `chore` | Anything else (tooling, repo housekeeping) |
| `revert` | Reverting a previous commit |

Scopes: `core`, `ui`, `engine`, `sqlite`, `postgres`, `grid`, `editor`, `sample`, `deps`, `release`.

Examples:

```
feat(grid): copy a whole row as tab-separated values
fix(postgres): report authentication errors instead of a pool timeout
build(deps): upgrade iced to 0.14
feat(core)!: replace the connection URL with PostgresConfig

BREAKING CHANGE: ConnectionConfig::Postgres now takes a PostgresConfig.
```

- Summary line: at most 72 characters, imperative mood ("add", not "added").
- One logical change per commit; the build and the tests pass at every commit.
- A breaking change is marked with `!` after the type/scope **and** a `BREAKING CHANGE:` footer.

The pull request title follows the same format, because it becomes the squashed commit message.

---

## Pull requests and reviews

- **Target branch:** `develop` for `feature/`, `bugfix/`, `chore/` and `docs/` branches; `main` for
  `release/` and `hotfix/` branches (plus their back-merge PR into `develop`).
- **Size:** aim for under ~400 changed lines. Split larger work into a sequence of PRs.
- **Description:** fill in the template: what changed, why, how it was tested, screenshots for UI.
- **Changelog:** add an entry under `## [Unreleased]` in `CHANGELOG.md` for every user-visible change.
- **Reviews:** at least one approving review from a maintainer. The author never merges an
  unreviewed PR; address every comment or explain why not.
- **Merge strategy:**

  | From → to | Strategy | Why |
  |---|---|---|
  | `feature/*`, `bugfix/*`, `chore/*`, `docs/*` → `develop` | **Squash** | One clean, conventional commit per change |
  | `release/*` → `main` | **Merge commit** (`--no-ff`) | Keeps the release as a unit; the merge is tagged |
  | `hotfix/*` → `main` | **Merge commit** (`--no-ff`) | Same as releases |
  | `main` → `develop` (back-merge) | **Merge commit** | Brings release/hotfix commits back without rewriting them |

---

## Quality gates

Every pull request must pass, locally and in CI. The [CI workflow](.github/workflows/ci.yml) runs
these jobs on every PR and on every push to `develop` and `main`; branch protection requires all of
them to be green before merging:

| Job | What it checks |
|---|---|
| Format | `cargo fmt --all -- --check` |
| Clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings` |
| Test (Linux / Windows / macOS) | `cargo test --workspace --locked` on each OS |
| PostgreSQL | the PostgreSQL tests against a PostgreSQL 17 service |
| MySQL | the MySQL tests against a MySQL 8 service |
| SQL Server | the SQL Server tests against a SQL Server 2022 service |
| ClickHouse | the ClickHouse tests against a ClickHouse 25.8 service |
| Oracle | the Oracle tests against an Oracle Database Free service |
| libSQL | the libSQL tests against a libSQL server |
| MSRV (Rust 1.94) | `cargo check` with the minimum supported Rust version (`rust-version` in `Cargo.toml`) |

### CI for concurrent pull requests

Open independent PRs from `develop`. Pushing a new revision cancels the previous
CI run for that PR. Other PRs, branch pushes and manual runs have separate
concurrency groups. After another PR merges, update a branch that GitHub marks
as behind and wait for checks on the new commit before merging.

CI restores dependencies from `develop`. Only runs on `develop` save caches, so
parallel PRs do not each upload a copy of the bundled DuckDB build. A change to
the toolchain or dependencies can still require a rebuild. A maintainer can
warm the caches by running **Actions → CI → Run workflow** on `develop`.

The six database jobs run independently on Linux with the same stable Rust
toolchain and core dependencies. They share the `postgres` cache key, with the
PostgreSQL job as the only writer. If a job changes toolchain, build flags or
Cargo features, check whether it still needs the same dependencies. Clippy,
MSRV and the workspace tests keep separate caches per job and platform.

The workflow also accepts `merge_group` checks if a merge queue is enabled in
the future. This trigger does not enable automatic merging.

### Local checks

Run the same commands locally before pushing:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Changes that touch PostgreSQL code must also pass the PostgreSQL tests:

```sh
docker run -d --name castordb-pg -e POSTGRES_PASSWORD=castordb -e POSTGRES_DB=castordb_test \
    -p 127.0.0.1:55432:5432 postgres:17-alpine
CASTORDB_PG_URL=postgres://postgres:castordb@127.0.0.1:55432/castordb_test cargo test --workspace
```

Changes that touch MySQL code must also pass the MySQL tests. They work on MariaDB too, for example
with `mariadb:10.6`. The account needs `CREATE DATABASE`, because each test uses its own database:

```sh
docker run -d --name castordb-mysql -e MYSQL_ROOT_PASSWORD=castordb -e MYSQL_DATABASE=castordb_test \
    -p 127.0.0.1:53306:3306 mysql:8
CASTORDB_MYSQL_URL=mysql://root:castordb@127.0.0.1:53306/castordb_test cargo test --workspace
```

Changes that touch SQL Server code must also pass the SQL Server tests. The login needs
`CREATE DATABASE`, because each test uses its own database:

```sh
docker run -d --name castordb-mssql -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD=Castor_db1 \
    -p 127.0.0.1:51433:1433 mcr.microsoft.com/mssql/server:2022-latest
CASTORDB_MSSQL_URL=sqlserver://sa:Castor_db1@127.0.0.1:51433/master cargo test --workspace
```

Changes that touch ClickHouse code must also pass the ClickHouse tests. The user needs
`CREATE DATABASE` and `CREATE USER`. One test waits 35 seconds, so it only runs on request:

```sh
docker run -d --name castordb-clickhouse -e CLICKHOUSE_PASSWORD=castordb \
    -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1 \
    -p 127.0.0.1:18123:8123 clickhouse/clickhouse-server:25.8
CASTORDB_CLICKHOUSE_URL=clickhouse://default:castordb@127.0.0.1:18123/default \
    cargo test -p castordb-core --test clickhouse -- --include-ignored
```

Changes that touch Oracle code must also pass the Oracle tests. The user needs to create users,
because each test uses its own schema:

```sh
docker run -d --name castordb-oracle -e ORACLE_PWD=castordb -p 127.0.0.1:11521:1521 \
    container-registry.oracle.com/database/free:latest-lite
CASTORDB_ORACLE_URL=oracle://system:castordb@127.0.0.1:11521/FREEPDB1 cargo test --workspace
```

Changes that touch libSQL code, or the SQLite catalog it shares, must also pass the libSQL tests.
They drop every table of the database, so use one of its own:

```sh
docker run -d --name castordb-libsql -p 127.0.0.1:18080:8080 \
    ghcr.io/tursodatabase/libsql-server:latest
CASTORDB_LIBSQL_URL=http://127.0.0.1:18080 cargo test --workspace
```

UI changes must be tried in the running app (`cargo run -p castordb-ui`) and described in the PR,
with a screenshot when something visible changed.

### Screenshots

Use the built-in renderer for README images. It draws the application with the pointer
disabled and uses a fresh temporary copy of the SQLite sample database.

```sh
cargo test -p castordb-ui --locked app::screenshots::render_ -- --ignored
```

Review the PNGs in `target/readme/` and copy the ones you want to update to `docs/assets/`.
For a new view, add a capture in [screenshots.rs](crates/ui/src/app/screenshots.rs).
Use sample data only. Check screenshots for readable text, complete panels and the absence
of mouse pointers, blue tracking halos, hover tooltips and desktop overlays. For manual
captures, move the pointer outside the application and wait for any visual effects to fade.

---

## Versioning and changelog

- We use [Semantic Versioning](https://semver.org/): `MAJOR.MINOR.PATCH`.
  While the version is `0.y.z`, a **minor** bump may contain breaking changes; patches never do.
- The version lives in one place: `[workspace.package] version` in the root `Cargo.toml`.
- Releases are tagged on `main` with annotated tags `vX.Y.Z`.
- `CHANGELOG.md` follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Entries
  accumulate under `## [Unreleased]` and move to a dated version section during a release.

---

## Releases

A maintainer cuts a release when `develop` holds a version worth shipping.

```sh
# 1. Branch from develop
git switch develop && git pull --ff-only
git switch -c release/v0.2.0

# 2. Bump [workspace.package] version in Cargo.toml, run `cargo check` to refresh Cargo.lock,
#    and move the [Unreleased] changelog entries under "## [0.2.0] - YYYY-MM-DD".
git commit -am "chore(release): prepare v0.2.0"

# 3. Only bug fixes, docs and release chores from now on. Run the full quality gates.

# 4. Open a PR release/v0.2.0 -> main; after approval, merge with a merge commit, then tag main:
git switch main && git pull --ff-only
git tag -a v0.2.0 -m "CastorDB v0.2.0"
git push origin v0.2.0

# 5. Back-merge main into develop (PR main -> develop, merge commit), then delete the release branch.
```

Publishing binaries and the GitHub Release notes happen from the tag.

### Desktop packages

Run **Actions → Desktop packages → Run workflow** on `develop` with the published tag
(for example, `v0.1.0`). Check the logged source commit against the release. The workflow
builds the tag in a separate worktree, packages each native binary and checks that the
extracted app stays running for ten seconds. Packaging PRs exercise the same steps on
the latest release reachable from the base branch.

Download and unpack the four Actions artifacts. Verify each inner archive against its
`.sha256` file and combine those files into `SHA256SUMS`. Test the [sample flow](README.md#try-it)
on the target desktops. With maintainer approval, attach the four inner archives and
`SHA256SUMS` to the corresponding GitHub Release. Keep signing limitations in the release notes.

---

## Hotfixes

For an urgent bug in a released version:

```sh
git switch main && git pull --ff-only
git switch -c hotfix/v0.2.1

# Fix it with a test that reproduces the bug, bump the patch version, update the changelog.
git commit -am "fix(postgres): ..."
git commit -am "chore(release): prepare v0.2.1"

# PR hotfix/v0.2.1 -> main (merge commit), tag v0.2.1 on main, push the tag,
# then merge main back into develop (or into the open release/* branch, if there is one).
```

A hotfix contains the fix and nothing else.

---

## Code guidelines

- **Architecture:** `crates/core` has no GUI dependencies; `crates/ui` talks to it only through the
  engine's `Request`/`Event` channels. The UI thread never blocks: database work, file and keychain
  I/O run in tasks.
- **No `unwrap()`/`expect()`** in connection, introspection, query execution, cancellation or CSV
  export code. Propagate `DbError` (core) or show the error (UI). Tests may unwrap.
- **Secrets:** passwords never go to logs, `Debug` output, files or URLs kept on screen. Saved
  passwords live only in the OS keychain.
- **Language:** identifiers, comments, docs, commit messages and UI text are in English.
- **Tests:** every bug fix comes with a test that fails without it; new behaviour comes with tests.
  Core logic is tested in `crates/core/tests`; UI state logic with unit tests next to the code.
- **Dependencies:** versions are declared once in `[workspace.dependencies]`; prefer small, pure-Rust
  crates; justify new dependencies in the PR.

---

## Repository settings (maintainers)

Configure these once on GitHub (Settings → Branches / General):

- Default branch: **`develop`**.
- Branch protection for `main` and `develop`: require a pull request with at least 1 approval,
  require the CI status checks (all jobs above) to pass, require branches to be up to date, block
  force pushes and deletions, include administrators.
- `main`: allow merge commits only. `develop`: allow squash merging.
- Automatically delete head branches after merge.

---

## Working with Claude Code

The repository ships a shared Claude Code configuration so assistants follow this guide too:

| Path | What it does |
|---|---|
| `CLAUDE.md` | Project instructions loaded in every session (architecture, commands, these rules). |
| `.claude/settings.json` | Shared permissions: safe cargo/git commands are allowed; pushes always ask; force pushes, pushes to `main` and hard resets are denied. |
| `.claude/skills/feature/` | `/feature <name>`: start a feature branch, or finish it and open the PR. |
| `.claude/skills/release/` | `/release <version>`: run the release procedure step by step. |
| `.claude/skills/hotfix/` | `/hotfix <version>`: run the hotfix procedure step by step. |

Personal overrides go in `.claude/settings.local.json`, which is git-ignored.

## Working with Codex

[AGENTS.md](AGENTS.md) gives Codex the project instructions. The [repository skills](.agents/skills)
use the same step-by-step procedures as Claude Code so both assistants follow changes to Git Flow.

| Task | Example Codex prompt |
|---|---|
| Start a branch | `$feature start docs/postgres-setup` |
| Check a branch and prepare its PR | `$feature finish` |
| Prepare a release | `$release 0.2.0` |
| Patch a released version | `$hotfix 0.2.1 fix cancellation on PostgreSQL` |

In a trusted checkout, restart Codex to load the [command rules](.codex/rules/git-flow.rules).
They prompt for publishing commands and block common destructive Git commands outside the sandbox.
They match command prefixes only. Keep branch protection enabled on GitHub.
