---
name: feature
description: Start or finish a feature/bugfix/chore/docs branch in CastorDB following the project's Git Flow (branch from develop, Conventional Commits, quality gates, PR into develop). Use when starting new work, or when work on such a branch is done and ready for a pull request.
argument-hint: "start <type>/<topic> | finish"
---

# Feature branches (Git Flow)

Follow `CONTRIBUTING.md`; this is the step-by-step version. Read the current branch first
(`git branch --show-current`) and `git status`.

## start

Argument example: `start feature/42-csv-export` (types: `feature`, `bugfix`, `chore`, `docs`).
If no type is given, pick it from the request: new behaviour → `feature`, unreleased bug →
`bugfix`, tooling/deps/refactor → `chore`, documentation → `docs`.

1. Refuse to continue if the working tree has uncommitted changes that do not belong to this work;
   ask the user what to do with them.
2. `git switch develop`, then `git pull --ff-only` (ask first: it contacts the remote).
3. `git switch -c <type>/<topic>`. Name: lowercase kebab-case, optional issue number prefix.
4. Tell the user the branch name and what will happen next.

## While working

- Small commits, each passing the build and the tests, with Conventional Commit messages:
  `type(scope): imperative summary` (scopes: core, ui, engine, sqlite, postgres, grid, editor,
  sample, deps, release).
- Respect the architecture rules in `CLAUDE.md` (core/ui separation, no unwrap in DB code,
  no secrets in logs).

## finish

1. Run the quality gates and fix anything they report:
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
   If PostgreSQL code changed and `CASTORDB_PG_URL` is not set, say the PostgreSQL tests did not run.
2. Make sure `CHANGELOG.md` has an entry under `## [Unreleased]` for user-visible changes
   (Added / Changed / Fixed / Removed).
3. If the change touches the UI, ask the user to try it in the app before opening the PR.
4. Ask before pushing; then `git push -u origin <branch>`.
5. Ask before opening the PR; then
   `gh pr create --base develop --title "<type>(<scope>): <summary>" --body-file <filled template>`
   using `.github/pull_request_template.md`. The title becomes the squashed commit message.
6. Report the PR link. Do not merge it yourself unless the user explicitly asks; the merge
   strategy into `develop` is **squash**, and the branch is deleted afterwards.
