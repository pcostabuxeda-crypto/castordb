---
name: release
description: Prepare and ship a CastorDB release from develop only when a maintainer requests a release.
---

# CastorDB release

Follow [the shared release procedure](../../../.claude/skills/release/SKILL.md) for the requested
version. Apply [AGENTS.md](../../../AGENTS.md) checks before each commit. Confirm each marked action
unless already authorized. Verify the approved merge commit on `main` before tagging it and track
the back-merge into `develop`.
