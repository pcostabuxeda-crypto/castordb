<!--
Title: Conventional Commits, `type(scope): imperative summary`. It becomes the squashed commit.
Types: feat, fix, perf, refactor, test, docs, build, ci, chore, revert.
Scopes: core, ui, engine, sqlite, postgres, grid, editor, sample, deps, release.
Example: "feat(grid): copy a whole row". Mark breaking changes with `!` and a `BREAKING CHANGE:` footer.
Target: develop for feature/bugfix/chore/docs; main for release/hotfix. See CONTRIBUTING.md.
-->

## What and why

<!-- What changes and the problem it solves, in a few lines. Link the issue: "Closes #42". -->

## Changes

<!-- Delete the crates you did not touch. -->

- **`castordb-core`:** <!-- drivers, engine, export, import, API changes -->
- **`castordb-ui`:** <!-- views, messages, shortcuts; add screenshots for visible changes -->

## How it was tested

- [ ] `cargo fmt --all`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace --locked`
- [ ] PostgreSQL tests (`CASTORDB_PG_URL`), if PostgreSQL code changed
- [ ] Tried in the app (`cargo run -p castordb-ui`), if the UI changed

<!-- Describe manual checks. -->

## Checklist

- [ ] Branch name and commits follow CONTRIBUTING.md
- [ ] `CHANGELOG.md` updated under `## [Unreleased]` for user-visible changes
- [ ] No `unwrap()`/`expect()` added to connection, query, cancellation or export code
- [ ] No passwords or connection URLs in logs, `Debug` output, files, screenshots or this PR
