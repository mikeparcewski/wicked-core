category: changed
Changelog entries are now one file per PR in `changelog.d/` instead of edits to `CHANGELOG.md`, so pull requests no longer conflict on the changelog. A `changelog fragment` CI job checks it; the release step runs `node scripts/changelog-fragments.mjs flush` to fold the fragments into `[Unreleased]` before the hand-curated release entry. Docs-only and bot PRs are exempt.
