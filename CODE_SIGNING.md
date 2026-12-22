# Code signing policy

**Current status:** CastorDB releases are not code signed yet. Windows builds are unsigned, and
macOS builds are ad hoc signed without notarization. Compare your download with the
`SHA256SUMS` file on its [release page](https://github.com/pcostabuxeda-crypto/castordb/releases).

We plan to apply to the [SignPath Foundation](https://signpath.org) for free code signing of the
Windows builds. This page describes the rules we will follow. If the project is accepted, the
publisher shown by Windows will be SignPath Foundation, and this page will say so.

## What gets signed

- Only `castordb.exe`, built from a tagged commit of this repository by the
  [Desktop packages](.github/workflows/package.yml) workflow on GitHub-hosted runners.
- Its product name is always `CastorDB` and its product version matches the release tag.
- A maintainer approves every signing request by hand.

## Roles

| Role | Who |
| --- | --- |
| Authors and reviewers | [@pcostabuxeda-crypto](https://github.com/pcostabuxeda-crypto) |
| Approvers | [@pcostabuxeda-crypto](https://github.com/pcostabuxeda-crypto) |

Everyone with a role uses multi-factor authentication on GitHub, and on SignPath once the project
has access. Changes from other contributors are reviewed before they are merged.

## Privacy policy

This program will not transfer any information to other networked systems unless specifically
requested by the user or the person installing or operating it.

CastorDB has no telemetry, accounts or update checks. It connects to the database servers and SSH
hosts you enter, and runs the SQL you give it. That SQL can itself reach other systems, for example
when a DuckDB query reads a remote file. [Uninstall](README.md#uninstall) lists what CastorDB
stores on your computer.

## Report a problem

If a signed file looks wrong or does not match this policy, follow [SECURITY.md](SECURITY.md).
