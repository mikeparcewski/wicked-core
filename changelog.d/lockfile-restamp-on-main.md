category: none
CI only: the job that pins the published platform packages in core-ts's lockfile also runs on a push to main that changes core-ts's `package.json`, so a version that reaches main after its release is pinned too. (Fixes #2026)
