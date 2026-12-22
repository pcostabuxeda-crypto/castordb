# Security policy

CastorDB connects to your databases, runs the SQL you give it and stores saved passwords in the
OS keychain. Please report security problems privately so they can be fixed before they are public.

## Supported versions

| Version | Security fixes |
| --- | --- |
| 0.2.x | Yes |
| < 0.2 | No |

Fixes ship as a patch release of the latest minor version (for example, `v0.2.1`).

## Reporting a vulnerability

**Do not open a public issue.** Report it in one of these ways:

1. [Report a vulnerability](https://github.com/pcostabuxeda-crypto/castordb/security/advisories/new)
   through GitHub Private Vulnerability Reporting (**Security → Advisories → Report a vulnerability**).
2. If that is not available, contact the maintainer,
   [@pcostabuxeda-crypto](https://github.com/pcostabuxeda-crypto), and ask for a private channel
   without describing the problem.

This especially covers:

- **SSH tunnels:** a tunnel that accepts an unknown or changed host key without the user's
  confirmation, or stays open after its connection closes.
- **Credential storage:** saved passwords, SSH passwords or key passphrases leaving the OS keychain (Windows Credential Manager, macOS
  Keychain, Secret Service), or appearing in `connections.toml`, logs, query history, `Debug`
  output, error messages or the window.
- **SSL/TLS:** a PostgreSQL connection that ignores the selected SSL mode, downgrades it or accepts
  a connection it should reject.
- **Query execution:** SQL that runs without the user asking for it, against the wrong connection,
  or outside the transaction the user expects (table edits, CSV import).
- **File handling:** opening, importing or exporting a file that reads or writes outside the path
  the user chose.

Include the CastorDB version, your OS and the shortest steps to reproduce it. Use the built-in
sample database or a local test server.

**Never include real connection URLs, passwords, hostnames or production data** in a report, even a
private one. Replace them with placeholders such as `postgres://user:PASSWORD@localhost/test`.

## What to expect

The maintainer acknowledges the report, confirms whether it is a vulnerability and agrees a fix and
disclosure date with you. Once the fix is released, the advisory is published and credits you
unless you prefer otherwise.
