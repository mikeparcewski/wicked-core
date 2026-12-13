# Changelog fragments

Every PR adds **one new file** here (one per distinct change; more than one is fine), `changelog.d/<slug>.md`, and does **not** edit `CHANGELOG.md`. Two PRs
then do not conflict on the changelog. (Two PRs that pick the same slug do conflict on that one new file; rename one fragment and the conflict is gone.) The release step folds the fragments into a `CHANGELOG.md` section.

```
category: fixed
What a user sees now, in one or two sentences. (Refs #123)
```

- `<slug>` is lowercase letters, digits, `.`, `-`, `_`, e.g. `pr-2234-team-graph-relay.md` (the PR number or branch name keeps it unique).
- `category`: `added`, `changed`, `deprecated`, `removed`, `fixed`, `security` or `known-limits`.
- Nothing user-visible (refactor, test-only, CI)? Add a fragment with `category: none` and a line saying why, or label the PR `changelog-exempt`.
- Not needed: docs-only PRs, dependency-bot PRs, and release PRs (they assemble the fragments). If a fragment merges after you flushed, merge main and run `flush` again.
- `node scripts/changelog-fragments.mjs validate` checks your file; the PR's `changelog` job runs `check-pr`.
- Release: core's release step curates `[Unreleased]` by hand (the `- **core-ts X.Y.Z** — …` bullets that `scripts/changelog-section.py` reads). Start it with `node scripts/changelog-fragments.mjs flush`, which puts every fragment's bullet at the top of `[Unreleased]` and deletes the files, then curate as before. A release PR must leave no fragment behind.
