# CastorDB instructions for Codex

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the shared Git Flow and code guidelines.
Reply in the contributor's language. Write code, comments, UI text, docs, commits and PRs in English.

## Before editing

- Check `git status -sb`. Preserve unrelated work. Never commit on `develop` or `main`.
- Start `feature/`, `bugfix/`, `chore/` and `docs/` branches from an up-to-date `develop`.
  Use the repository's branch names even when a client suggests another prefix.
- Only start a release from `develop` or an urgent hotfix from `main` on a maintainer's request.

## Code and checks

- Keep `crates/core` independent of the GUI. Use engine `Request` and `Event` channels in
  `crates/ui`. Run blocking file and keychain work off the UI thread.
- Propagate errors without `unwrap()` or `expect()` in connection, introspection, query,
  cancellation and CSV export paths. Keep passwords out of logs, Debug, files and displayed
  URLs. Store saved passwords only in the OS keychain.
- Declare versions in the root `[workspace.dependencies]`. Test new behaviour and regressions.
  Add user-visible changes to `CHANGELOG.md` under `[Unreleased]`.
- Before each commit, run all three checks and resolve failures.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

For PostgreSQL changes run the tests with `CASTORDB_PG_URL` set. For UI changes run
`cargo run -p castordb-ui`, try the changed flow and include a screenshot for visible changes.
Use cursor-free captures for documentation and PRs. Follow the
[screenshot workflow](CONTRIBUTING.md#screenshots) and check every image for a mouse pointer,
pointer halo, hover tooltip or desktop overlay before sharing it.
Report skipped checks.

## Publishing

- Use Conventional Commits and [.github/pull_request_template.md](.github/pull_request_template.md).
  Squash ordinary PRs into `develop`. Merge releases and hotfixes into `main` with a merge
  commit, tag the merged commit and back-merge into `develop`.
- Get user authorization for pushes, opening or merging PRs, tagging, publishing releases
  and deleting branches. Wait for maintainer approval and green CI before merging.
- Never force-push, push directly to or delete `main` or `develop`, hard-reset shared history
  or force-clean the working tree. These rules also apply to tools outside the shell.
