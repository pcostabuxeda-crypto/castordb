---
name: hotfix
description: Ship an urgent fix for a released CastorDB version with Git Flow (hotfix/vX.Y.Z from main, test-first fix, patch bump, PR to main, tag, merge back into develop). Only when a maintainer explicitly asks for a hotfix.
argument-hint: "<patch version, e.g. 0.2.1> <short description of the bug>"
disable-model-invocation: true
---

# Hotfix vX.Y.Z

Follow the "Hotfixes" section of `CONTRIBUTING.md`. A hotfix contains the fix and nothing else.
Stop and ask at every step marked **(ask)**.

1. Validate the version: it must be the latest tag with the patch number increased by one.
2. `git switch main`, **(ask)** `git pull --ff-only`, then `git switch -c hotfix/vX.Y.Z`.
3. Write a test that reproduces the bug and fails. Then fix the bug with the smallest change
   that makes it pass. Commit: `fix(<scope>): <summary>`.
4. Bump the patch version in `[workspace.package]` of the root `Cargo.toml` (`cargo check` to
   refresh `Cargo.lock`), add a `## [X.Y.Z] - YYYY-MM-DD` section with a `### Fixed` entry to
   `CHANGELOG.md`, and commit `chore(release): prepare vX.Y.Z`.
5. Run the full quality gates (fmt, clippy `-D warnings`, tests, PostgreSQL tests if relevant).
6. **(ask)** Push and open a PR `hotfix/vX.Y.Z` → `main`.
7. After approval, **(ask)** merge with a **merge commit**, tag `main` with
   `git tag -a vX.Y.Z -m "CastorDB vX.Y.Z"` and **(ask)** push the tag.
8. **(ask)** Bring the fix back: PR `main` → `develop` (or into the open `release/*` branch if a
   release is in progress), with a merge commit. Resolve changelog conflicts so the fix appears
   in the released section, not under Unreleased.
9. **(ask)** Delete `hotfix/vX.Y.Z` locally and on the remote, then summarise with links.
