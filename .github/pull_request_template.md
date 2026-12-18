<!--
Title: Conventional Commit format, e.g. "feat(grid): copy a whole row" — it becomes the squashed commit.
Target: develop for feature/bugfix/chore/docs; main for release/hotfix. See CONTRIBUTING.md.
-->

## What

<!-- What changes, in a few lines. Link the issue: "Closes #42". -->

## Why

<!-- The problem it solves or the reason for the change. -->

## How it was tested

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] PostgreSQL tests (`CASTORDB_PG_URL`), if PostgreSQL code changed
- [ ] Tried in the app (`cargo run -p castordb-ui`), if the UI changed

<!-- Describe manual checks; add screenshots for visible changes. -->

## Checklist

- [ ] Branch name and commits follow CONTRIBUTING.md
- [ ] `CHANGELOG.md` updated under `## [Unreleased]` (user-visible changes)
- [ ] No `unwrap()`/`expect()` added to connection, query, cancellation or export code
- [ ] No secrets in logs, `Debug` output or files
- [ ] Breaking change? Marked with `!` and a `BREAKING CHANGE:` footer
