---
name: release
description: Cut a CastorDB release with Git Flow (release/vX.Y.Z from develop, version bump, changelog, PR to main, tag, back-merge). Only when a maintainer explicitly asks for a release.
argument-hint: "<version, e.g. 0.2.0>"
disable-model-invocation: true
---

# Release vX.Y.Z

Follow the "Releases" section of `CONTRIBUTING.md`. Stop and ask at every step marked **(ask)**.

1. Validate the version: SemVer, greater than the latest tag (`git describe --tags --abbrev=0`,
   or `0.0.0` if there is none). While on `0.y.z`, breaking changes bump the minor version.
2. Check `develop` is clean and up to date: `git switch develop`, **(ask)** `git pull --ff-only`.
3. `git switch -c release/vX.Y.Z`.
4. Bump `version` in `[workspace.package]` of the root `Cargo.toml`; run `cargo check` so
   `Cargo.lock` follows.
5. In `CHANGELOG.md`, move everything under `## [Unreleased]` into `## [X.Y.Z] - YYYY-MM-DD`
   (today's date), leave an empty `## [Unreleased]` above it, and update the compare links at the
   bottom if present.
6. Commit: `chore(release): prepare vX.Y.Z`.
7. Run the full quality gates, including the PostgreSQL tests (`CASTORDB_PG_URL`). Only bug fixes,
   docs and release chores may be added to this branch.
8. Ask the user to smoke-test the app (`cargo run --release -p castordb-ui`), using the README's
   "Try it" steps.
9. **(ask)** Push the branch and open a PR `release/vX.Y.Z` → `main`, titled `chore(release): vX.Y.Z`.
10. After the PR is approved, **(ask)** merge it with a **merge commit** (not squash), then on `main`:
    `git tag -a vX.Y.Z -m "CastorDB vX.Y.Z"` and **(ask)** `git push origin vX.Y.Z`.
11. **(ask)** Back-merge: PR `main` → `develop` with a merge commit (or a local
    `git merge --no-ff main` on a branch, then a PR), so `develop` contains the release commits.
12. **(ask)** Delete `release/vX.Y.Z` locally and on the remote.
13. Summarise: version, tag, PR links, and the changelog section for the GitHub Release notes.
