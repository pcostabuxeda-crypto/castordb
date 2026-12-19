---
name: hotfix
description: Patch a released CastorDB version from main when a maintainer explicitly requests an urgent hotfix.
---

# CastorDB hotfix

Follow [the shared hotfix procedure](../../../.claude/skills/hotfix/SKILL.md) for the requested
patch version and regression. Apply [AGENTS.md](../../../AGENTS.md) checks before each commit.
Confirm each marked action unless already authorized. Verify the approved merge commit on `main`
before tagging it and identify any open release branch before bringing the fix back.
