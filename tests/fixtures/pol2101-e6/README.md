Provenance: the E6 scratch repo (a ledger package) at its base commit 2be914b. `package.json` is that
commit's own manifest, minus its author line. `change.diff` is `git diff` of a fix for the task the E6 run was given (refuse a
`create` id that is not a single path segment, in `lib/domain-store.mjs`, with a test and a changelog
line): the same command `worktree_diff` runs (src/rule_check.rs). The run's own diff text was not kept by
its lane, so the hunks are a reconstruction of the same shape and file set, not the run's bytes.
