# Changelog

All notable changes to `wicked-core`. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
versions follow [SemVer](https://semver.org/).

Two release tracks share this file, newest entry first regardless of track:

- **engine** — the root Rust crate (git tags `vX.Y.Z`; not on crates.io — see ISS-010 below).
  Headings: `[X.Y.Z]`.
- **core-ts** — the npm binding [`wicked-core-ts`](https://www.npmjs.com/package/wicked-core-ts)
  (git tags `core-ts-vX.Y.Z`), which bundles the engine at its release commit. Headings:
  `[core-ts X.Y.Z]`. An npm release therefore ships engine changes even when the engine
  version number does not move.

## [Unreleased]

- **core-ts 0.21.1** — 2026-12-31. Two fixes for independent review.

  The engine reports unfinished background work and unavailable process checks in its operator log. These diagnostics no longer change an agent’s reply or invalidate the final line of a verdict.

  A report judge can check the commits a report cites against the current checkout’s history. The engine supplies dates, parent IDs and short diffs for cited source paths within a fixed budget. It flags unresolved citations. The judge still decides whether the evidence supports the report.

  Upgrade the Node binding and its platform package together. The public API is unchanged.

- **core-ts 0.21.0** — 2026-12-30. A decision job now waits for the operator’s choice on the current decision step. A plan approval, an answer on an earlier step or an agent’s description of a choice cannot complete that job. Existing runs retain their recorded decisions.

  Upgrade the binding and its platform package together. Hosts that approve a delivery requiring a person must pass the authenticated human decision to the binding. A missing assertion leaves the request open. Check the installed engine’s capabilities before enabling these actions.

  The suite health workflow restricts fixes to tests and test helpers. The worker checks committed, staged and working tree changes against the run’s original commit. If the comparison fails, the fix stays unapproved. Planning also recognizes bold risk scores and gives workflow authors a single output format.

  A read-only OpenCode reviewer in a container can open an assigned draft in its run’s approved directory when the directory is mounted and administrator policy permits access. No new mount is added. Rust hosts using struct literals should initialize the new optional review root to `None` and the test scope fields to `false` on legacy records.

- **core-ts 0.20.1** — 2026-12-30. Container checks can now test a new npm project before its first lockfile is committed.

  The engine resolves the manifest in a separate pod with install scripts disabled. Checks run offline with read-only dependencies. The checkout stays unchanged. A different resolved lock invalidates earlier results. If the base also lacks a lockfile, a failed check stays failed because the engine cannot establish a comparable baseline.

  When you create an MCP server, the first step generates the project so the engine can prepare dependencies for the builder. The builder then implements and probes the server. Independent checks, reviews and the installation decision still follow.

  The cache record adds optional `lockSha256` and `lockOrigin` fields for engine-resolved installs. Rust callers constructing `CacheUse` directly can fill the new fields with `..Default::default()`.

- **core-ts 0.20.0** — 2026-12-29. Minor release on 0.19.2: it adds launch options, capability methods, an event and two built-in workflows. Install it with `npm install wicked-core-ts` or the exact version. Built against wicked-estate 0.40.1 from crates.io (0.19.2 used 0.40.0).

  Added to the API (nothing is removed):
  - Launch options `helperGateSeats` (reviewer seats for the run), `rigorProfile` (`auto`, `low`, `medium` or `high`) and `standInModelsJson` (the models each sign-in offers). `Core.supportsHelperGates()`, `Core.supportsRigorProfiles()` and `Core.supportsCommitBase()` say whether an installed version has them; the last one covers a `baseRef` of `commit:<sha>`.
  - Event `unitReviewStarted`: the work of a step has returned and its isolated quality review starts.
  - Built-in workflows `infrastructure` and `workflow-author`. Both answer in text and change nothing.

  Behavior to know before upgrading:
  - Known limit on Linux: use the default container floor. Do not run helpers without containers (`WICKED_SEAT_FLOOR=host`) until the first patch after this release: state files on the host may not be protected well enough in that mode. The default and macOS are not affected. Separately, a step in that mode can rarely fail at its start with a `bwrap` message; a retry helps with that start problem only.
  - The test-writing workflow `qe-author-tests` has a fifth step, acceptance, and its delivery requires a QE acceptance verdict.
  - A run is not started on a GitHub, GitLab or Azure DevOps clone whose `remote.origin.fetch` maps another branch onto the default branch.
  - An allow or deny rule with a file pattern in `applies_to` or `excludes` is refused when it is written, imported or edited.
  - A flag the triage judge proposes for a retry pauses the run for a person, except `--skip-git-repo-check`.
  - Images that Core manages for helper CLIs, except the optional Antigravity image, are checked before a containerized job uses them; a passed check counts for 24 hours.
  - With two agents, when one drops out, the other one also goes on with the next step that only explores. Whoever gathered the findings never rechecks them.
  - An agent that gives no output past its limit is now out for the rest of that run, with the reason shown, and later steps go to another agent. If no other agent may take the step, the run pauses for a decision. A person can bring the agent back; that does not clear a sign-in, a quota or another restriction. Needs a launcher that reports the silence (`reassignSilentUnit`).
  - With two agents, when one drops out (silent, signed out or out of quota), the other one now goes on with the next writing step instead of the run pausing. Both stay authors, so neither can review that work.
  - Checking a pull request rule again, or skipping it with a reason, after a delivery that worked no longer delivers a second time. The rule is judged on the exact text that was published, so a closed or merged pull request, or a main branch that moved, no longer causes a second pull request or a refusal. Approve requests a new delivery with fresh confirmation of the tree and commit. Older deliveries without recorded text retain their rule results until an authorized decision.
  - With two agents, a bug fix or a new MCP server can get its independent review again. The second agent may first look into the bug, or into the service the server is for, and later review what the lead built. Before, that review did not count, and a job that requires a review by another agent could not be delivered.

  This release is **not certified for unattended operation**. A run can pause for a human decision.

  See the [full 0.20.0 changelog](https://github.com/mikeparcewski/wicked-core/blob/core-ts-v0.20.0/CHANGELOG.md#unreleased) for the managed helper versions and other changes in this release.

- The AI helpers that ship with the engine are now Claude Code 2.1.358, Codex 0.180.0, OpenCode 2.6.7, GitHub Copilot CLI 1.0.129 and Pi 1.11.0. Core builds a missing managed image when you first use that helper. A compatible image you already have or a custom image you select may use a different version. Codex still runs without stopping for approvals. If your organization does not allow that, Codex says so and uses the policy your organization requires. Scheduled automations, new in OpenCode, are switched off for governed work.
- A run is no longer started on an Azure DevOps clone whose `remote.origin.fetch` can fill the default branch's name with another branch (for example `release` on `origin/main`). The error names the setting to correct. Before, a run could start from one branch and be delivered onto the other without a word. A run that exists already stops at its delivery step with the same reason: correct the setting, run `git fetch origin` and start a new run. A single-branch clone's mapping, and extras such as pull requests kept under `origin/`, are fetched as before. A clone that fetches from another server and only pushes to Azure DevOps is not covered. (Fixes #1994)
- Importing an eval corpus with a Postgres team store set no longer creates the default `~/.wicked-estate/knowledge.db`. The import into that path is refused and says how to name another file. (Fixes #2219)
- An ordinary fix no longer pauses a power run because of an unchanged `package.json` script near its edit, or because a separate test file (not shell or YAML) deletes files with calls such as `rmSync` or `rm -r`. Code outside test paths, shell files and YAML files are read as before. (Fixes #2225)
- A run is no longer started on a GitHub or GitLab clone (an `https` or SSH address on github.com or gitlab.com) whose `remote.origin.fetch` can fill the default branch's name with another branch, also when git can sign in by itself. The error names the setting: correct it, run `git fetch origin`, then start a new run. A run that exists already stops at its delivery step with the same reason. Before, a run could start from the other branch. An SSH host alias from your own SSH settings is not covered. (Fixes #2318)
- When worker admission is pending, for example because of a quota or insufficient memory, Core pauses if run confirmations are on or the step calls for a human decision after it runs. The pause shows the cluster’s reason when available. Retry the same helper or stop the run. Without either requirement, Core can still try another eligible helper.
- Two new workflows help plan infrastructure and draft a reusable workflow. A sourced report can go back to its writer after a failed check. The test-writing preset adds a fifth declared step for acceptance after verification and review. If the acceptance step cannot isolate the repository checks it needs, the run can pause for your decision.
- Core updates the optional Antigravity adapter and its sign-in instructions. Set `WICKED_AGY_PAUSED=1` to exclude Antigravity from fallback judges, including an explicit fallback list.
- Appending a turn keeps the original turn’s prompt-only restrictions. Core accepts a valid short risk rating from the lead for the current brief. Host Codex can assess a task without a repository under Core’s read-only rules. Plans and workflows can name a reviewer.
- Retained output, streamed chunks and edited units keep continued source lines separate when the field needs no masking. If a field contains sensitive text, those lines can remain joined after masking.
- Advisory rules can match the files a change touches. Core rejects recognized file patterns such as `tests/**` and `./package.json` when an allow or deny rule is written or imported. In previously stored rules the file pattern stays inactive, while other selectors can still match. A judge’s “kept” verdict on a built-in process rule can become “waived” when its reason quotes a matching passage from the user’s instructions and signals a conflict outside the quotation. Core looks for a term such as “conflicts”, “overrides” or “waived” and checks for negation. The quoted passage must be at least eight characters after normalization, which includes lowercasing and collapsing whitespace. This is a text check and can occasionally misread a verdict; it never blocks a gate.
- Added a helper that compares the addresses of Postgres repository graphs without the user information before the host. Core uses it to restore a masked database user in built-in tool steps.
- Core applies selected rigor and reviewer assignments on eligible plans. A helper can take over a failed build. If it writes the work, it may no longer be eligible to review it. A later review can pause for a decision. Some repository plans need a judge separate from the writer and reviewer. Even a critique of a read-only answer can require another helper.
- Reassigning a step can now cancel its local validator, stand-in and rule judge calls. This excludes validator requests sent over the execution bus, failure triage, replanning after a send-back and delivery-stage judging.
- Judges of review reports can see operator decisions and Core’s check and quality results. API clients can follow isolated quality reviews through `unitReviewStarted`. Core can record the verdict from a reviewer’s reply and return redacted findings to the builder on failure. Reviewers should end with their verdict. A clear FAIL can still count before a closing remark. When Core relies on the reply alone, a PASS must appear on the final nonblank line.
- On runs that track stand-in consent, retry options for judging a review exclude the work’s creators from ordinary judging. Core can identify an approved stand-in or report that consent is needed. If an acceptance review gave no verdict, an approved stand-in can review it again.
- Launch requests can include optional rigor and helper gate settings (`rigorProfile`, `helperGateSeats`). Core stores these choices with a plan, including one created from a preset, and applies them. A launch without a governed plan that has a step producing work is refused when it names one; helper gates are also refused in power mode and with reduced assurance.
- When a worker finishes and a built-in check rejects its output, Core can retain the record of model providers the worker called. A lead’s review of a team member’s step no longer makes that record unknown on its own.
- If an earlier run kept a worktree or branch at a different commit, Core refuses to reuse its run ID for the new review. Start the review with a new ID.
- A repository review can open at a specific commit in its own worktree. Choose a review without delivery to use this option.
- Core can resolve the configured CLI for a Studio seat profile while keeping its credential key and model route. Multiple profiles can share a login. Different profile names alone do not establish independent review.
- A Claude or Codex helper standing in for a review step or judge can use another model from the catalog saved at launch. The two models can share a sign-in.
- Core checks supported CLI images before running work in containers. The first job after the cached result expires can wait or be refused. To repeat the check, run `wicked-core seat-image check <cli>` for the standard image or retry the job for a repository-specific image. If Core refuses a rebuilt image because it no longer matches the saved selection, run `wicked-core seat-image update <cli>` online. `cluster inspect` helps choose a Kubernetes setup. The optional Antigravity image moves to 1.6.1 and skips this compatibility probe. Its managed Google sign-in is off by default.
- When a team stores code graphs in PostgreSQL, built-in tool steps can restore a masked database user. Core explains when a launch needs a repository graph address and the repository has none.
- Reassigning a step can now stop work still running for the replaced attempt after its first turn has ended. The replacement keeps its own launch number.
- OpenCode and Antigravity seats in containers can report running token counts during a turn. OpenCode can also report cost when available.
- When the check of a helper's container image that Core manages runs out of time, Core now runs it once more before it refuses the job. For opencode this also covers a server start or a command that hits its own time limit. A check that failed is not repeated, and a passed check still counts for 24 hours. If the second attempt runs out of time too, the job is refused, and the message says that the computer may be busy and how to repeat the check. Before, one slow check on a busy computer refused a job although the image had not changed. (Fixes #2315)
- A correct QE acceptance case with two tests of the same name no longer ends INCONCLUSIVE for that reason when both runs of its negative control list the same tests in the same order. A case whose tests log more than 64 KiB no longer does because of its log. (Fixes #2156)
- When the event queue's lock file cannot be opened or locked, the daemon now says so once on stderr, with the path and the error. Events are still queued as before. (Refs #2247)
- When every statement on a piece of code is retired and a later domain-model build states one again, its requirement gets its old id back, so an override on that id no longer shows as orphaned. Ids dropped before this version, and requirements an operator retired, do not come back. (Fixes #1927)
- When a step fails, the triage judge can no longer add a flag of its own choice to the retried seat. Only `--skip-git-repo-check` is applied without a person; every other flag pauses the run at the triage gate with the flag named, and a retry from that gate runs without it. Before, only flags with certain words in them were stopped, so some that widen what a seat may do were applied unasked. The judge's prompt now says which flag it may use.
- A domain model that Core builds now passes its own schema when a value names the claim it belongs to as a single number (`of`): Core writes it as a list with one entry. Build a saved model again to correct it. (Refs mikeparcewski/wicked-garden#1767)
- **core-ts 0.19.2** — 2026-12-20. Patch release on 0.19.1; npm `latest`. Install it with `npm install wicked-core-ts` or the exact version. Built against wicked-estate 0.40.0 from crates.io, as 0.19.1 is.

  What changed:
  - A demo plan can state `take_minutes` (20 to 150, default 20), so a real 30 to 120 minute run can be recorded (core#2278, for crew#2292).
  - A seat record may declare `review_models`: a stand-in on that seat runs a model other than the builder's, or is refused (core#2280).
  - A built-in `apps-turn-solo` preset for an app change on one seat (build and check, no review step). It is only launched on the explicit one-seat path, so no existing launch changes (core#2279).
  - Release and CI only, no change for users: the mini-verify-pr workflow and the napi release workflow fix (core#2275, core#2273).

- A built-in `apps-turn-solo` preset for an app change on one seat: the turn's build and check steps and no review step, launched only on the person's explicit one-seat choice (the reduced-assurance word) and never as an independent review; `apps-turn` and `apps-publish` are unchanged and still refuse that word. (Refs wicked-crew#2313)
- A demo plan can state `take_minutes` (20 to 150, default 20) so a real 30 to 120 minute run can be recorded; a value out of range is refused, not shortened. (Refs crew#2292)
- A seat record may declare `review_models`: a stand-in on that seat then runs a model other than the one its template pins (the builder's), records both on the binding (`model`, `builderModel`), and is refused (never run on the builder's model) when the builder's model is unknown or no other is declared. Records without the field behave as before. A model-distinct stand-in stays a stand-in, never independent.
- **core-ts 0.19.1** — 2026-12-17. Patch release on 0.19.0; npm `latest`. Install it with `npm install wicked-core-ts` or the exact version. Built against wicked-estate 0.40.0 from crates.io, as 0.19.0 is; wicked-crew 0.28.1 depends on it exactly.

  What changed (core halves of the 0.28.1 patch, from the release candidates 0.19.1-rc.1 and rc.2 on `next`):
  - A stand-in grant answered at a held judge now re-seats the later units that were planned on a seat the run benched, and a stand-in seated review is never moved onto a real seat, so one grant covers every role of the job (core#2265, for crew#2230).
  - The Apps build-turn review is no longer told to read a fixture contact sheet the turn check never renders; it judges the checked files in its worktree and names the tree the check's output belongs to (core#2267, for crew#2236).
  - The seat probe no longer reads a version or build number such as `10.0.26100.401` as an HTTP 401/403/429, which marked a healthy Windows shell as an auth failure (core#2271).
  - Release and CI only, no change for users: an opt-in (default hosted) path for the two macOS release build legs and an opt-in macOS test workflow on a private runner (core#2268, core#2269), and a clock-independent verifier test (core#2270).

  Known limits and certification status are the 0.19.0 ones: not certified as unattended; see the 0.19.0 entry below and the wicked-crew 0.28.0 release notes. Refs [wicked-crew#2230](https://github.com/mikeparcewski/wicked-crew/issues/2230).

- A stand-in grant answered at a held judge now re-seats the later units that were planned on a seat the run benched, and a stand-in seated review is never moved onto a real seat, so one grant covers every role of the job. (Refs wicked-crew#2230)
- The Apps build-turn review is no longer told to read a fixture contact sheet the turn check never renders, and is told to judge the checked files in its worktree and to name the tree the check's output gives, not `HEAD^{tree}` (the run's base). (Refs wicked-crew#2236)
- The seat probe no longer reads a version or build number such as `10.0.26100.401` as an HTTP 401/403/429, which marked a healthy Windows shell as an auth failure; it now takes the version from the first non-empty output line. (Refs main CI run 49982982346)
- **core-ts 0.19.0** — 2026-12-15. Team mode on a shared Postgres store, and the seat and governance work that came with it. Install it with `npm install wicked-core-ts` (npm `latest`). It is built against wicked-estate 0.40.0 from crates.io, and wicked-crew 0.28.0 depends on it exactly.

  It carries every entry below, which was first published in the release candidates 0.19.0-rc.1 to rc.5 (npm dist-tag `next`): the team-store pieces (records on the team Postgres store, one daemon per store, audit, decision and broker read-back), the POL-2101 judge's stack facts (including a greenfield build), seat fixes (a Copilot creator can edit on the container floor, a judge whose tooling is denied is replaced), local-model seats, and the strict SCOPE parse.

  **Known limits and certification status.** This release is **not certified as unattended**. The one gate run that ran unattended (0 human answers) was the E6 change run; its independent reviewer was a local pi model on one run. The J6 (editor and MCP build) journeys are PARTIAL: the builds still need the stand-in judge choice, a workflow gate approval and the install consent, and the MCP run needed several labelled test-human answers. Judge seats were limited during the final round (Copilot quota exhausted and benched, agy and pi signed out), so the judge and the reviewer were often the same model family (a stand-in codex). Both Copilot creator results are preserved: the RC.2 run on 12-12 rejected the Copilot creator unit (edits denied), which was the defect fixed by core#2216; the published RC.2 re-run on 12-13 had the Copilot creator edit and commit. Exact-candidate Copilot retests on RC.4 and RC.5 could not run (quota exhausted); that is an evidence-strength limit, not a release gate.
  The named known limits are listed in the release notes on the GitHub release.

- **The directory importer keeps credentials out of the shared store and reports what it could not read (Refs crew#2155).** Imported content is redacted of credential URLs and token shapes; the whole value of every credential-named key (estate's key rule: `accessToken`, `client_secret`, `pwd`, `pass`, `cookie`, `auth`, `session`, `signature`, ... whatever the value's type) is masked in JSON, and the same rule masks `key=value` / `key: value` pairs in text files (`.env`, `.ini`, `.yaml`, `.jsonl`, logs): the rest of the line after a credential key (or through its closing quote or bracket, or a YAML block scalar), and any `Bearer`, `Basic` or `Token` value; store error messages are scrubbed too. An opaque value in free text under an unremarkable key cannot be recognised, and a file's relative path (in the node's name and id) is stored as written. A directory that cannot be listed, an entry that cannot be read, or a listing cut at the entry cap is reported (`failed` / `truncated`), never skipped silently; a hardlink is an ordinary file and is read; on Windows the walk is by path. `Core.copyGovernanceEvents` accepts only a `postgres://` team store as its target (a local path is refused).
- **A directory of local records can be landed on the team store (Refs crew#2155).** The QE acceptance ledger, vault evidence and learnings are plain files that a seat writes (it never holds the database credential), so a team run's proof sat on one machine's disk. `Core.ingestTeamRecords(root, label, scope, toDb, dryRun)` walks a tree read-only and lands every regular file as one append-only `team_record` node on a `postgres://...?schema=` store, under the id `<label>/<scope>/<relative path>@<sha256, 16 hex>`: the same bytes land once however often and from wherever they are ingested, a changed file is a new record beside the old one, a link is never followed or ingested, a file over 64 MiB is refused, JSON and text up to 256 KiB ride in the node and anything else carries its hash and size only. A dry run writes nothing and does not create a missing target.
- Failed team-store writes are classified by estate's `ErrorKind` (connection down vs refusal vs resource limit), and repeated timeouts are bounded (Refs crew#2155, core#2254). Known limits of the classification: the estate `Connection` kind covers dead or restarting connections, and also Postgres `53300` (too many connections) and a pool-acquire timeout, not only dead connections; and a held writer lock (`WRITER-BUSY`) is `Error::Invalid`, not a storage error, so it is not classified here.
- **A settled QE ledger lands on the team store by itself (Refs crew#2155).** When the daemon exports `WICKED_QE_TEAM_DB` (a `postgres://...?schema=<prefix>_qe` spec), a QE unit that settles appends its ledger root to `ingest-queue.ndjson` beside the outbox and wakes a worker thread; the engine never waits on the network. The worker lands each queued ledger with the importer (content-addressed, idempotent; every file lands, except that a root that vanished before its ingest, or a walk the caps truncated, is accepted as done), retries an unreachable store or one that is not taking writes with a doubling pause and no poison attempt, decided by wicked-estate's structured `ErrorKind` (read-only, connection, serialization and deadlock wait; a statement timeout counts toward a bound of its own, three timeouts per attempt, and sends the entry to the back so it cannot stall the ledgers behind it; a refusal spends an attempt), a panic in one entry spends that entry's attempt, finishes leftovers of an interrupted pass first, never deletes a queue file before every unfinished entry is back, and moves an entry that fails 8 times to `ingest-dead.ndjson`. `Core.spawn` resumes entries an earlier run left. The variable carries the database credential and is stripped from every spawn. Inert without it. `Core.liveQeIngestSupported()` lets crew export it only to an engine that has this.
- **A second daemon on one team store is refused at start, with two stated exceptions (Refs crew#2155).** A daemon whose store cannot be asked at boot (`unknown`) starts without the guard, and one that loses its session while running warns and keeps serving. `Core.claimTeamDaemon()` takes a Postgres advisory lock keyed by the team store (its schema, so two teams in one database do not block each other), without waiting, and keeps it for the process's life: `claimed`, `held-elsewhere` (another daemon runs on this team store), `not-team`, or `unknown: <reason>` (password-free). `Core.teamDaemonLive()` asks the server whether this process still holds it (a dropped session or restarted server ends an advisory lock silently). The lock is on a connection of its own and is released when the process dies. Known limit: if the session is lost while running, the daemon is told (crew warns every 30 seconds) and keeps serving; it does not stop itself, so a replacement can claim the store meanwhile and two daemons can run until the operator acts. Known limit: the lock lasts as long as the holder's session, so a host that lost power or was partitioned can keep it until the server's TCP keepalive notices (hours by default); an administrator clears it in two steps (look at the backend holding advisory lock `wicked-core.team-daemon:<schema>` in THIS database and confirm it is the dead daemon's, then terminate that one pid; the SQL is in the PR body), and server-side `tcp_keepalives_*` settings shorten the wait.
- **Audit, decision and broker-call lines can be appended to the team store (Refs wicked-crew#2155).** crew keeps its audit trail, decision ledger and broker call ledger as append-only files, so in a team profile they sat on one machine. `Core.appendTeamRecords(toDb, kind, recordsJson, dryRun)` lands a batch of `{ id, line }` records (`audit_record`, `decision_line`, `broker_call`) on a `postgres://...?schema=<prefix>_audit` store as one transaction, idempotent by the caller's id (`<source>/<file>/<byte offset>`, so a batch re-sent after a crash lands once), append-only (an id that already holds a different record is rejected and that call writes nothing), with every string redacted of credential URLs; `Core.countTeamRecords(toDb, kind)` counts them read-only (a sanity figure: equal totals can hide a missing id). `WICKED_AUDIT_TEAM_DB` joins the variables stripped from every spawn. Nothing calls it yet (crew's shipper is the next change): local and non-team installs are unchanged.
- **The team's audit, decision and broker records can be read back (Refs wicked-crew#2155).** `Core.listTeamRecords(toDb, kind, filterJson)` returns a page from the team audit store: a time window by UTC day through the scope index (default 7 days, at most 400), filter by actor and run, keyset paging, 500 a page. A record's day comes from the field crew's writer uses (`ts`, `at`, or the broker's ISO `start`). `Core.teamRecordIds(toDb, kind)` lists the stored ids for the proof step. The engine only reads; who may read is crew's admin-only route.
- Changelog entries are now one file per PR in `changelog.d/` instead of edits to `CHANGELOG.md`, so pull requests no longer conflict on the changelog. A `changelog fragment` CI job checks it; the release step runs `node scripts/changelog-fragments.mjs flush` to fold the fragments into `[Unreleased]` before the hand-curated release entry. Docs-only and bot PRs are exempt.
- **POL-2101's substance judge also gets a stack on a greenfield build (Refs core#2212).** When the run's base tree has none of the manifests the engine reads (package.json, Cargo.toml, pyproject.toml at the root or in the changed directories), the dependency names and engines of the manifests the change itself adds are shown to the judge in the same fenced data block, labelled as the change's own unchecked claim; a base with any manifest behaves as before and the change's edits to it are never counted. Code that rebuilds what the standard library or a declared dependency provides is still BROKEN, and a rebuild the diff cannot show is still UNKNOWN. No rule, skip or waiver changes.
- **POL-2101's substance judge is shown the stack the change is made in, so a change on declared dependencies is no longer left unchecked as "judge unsure" (Refs wicked-core#2212).** The engine reads the dependency names and engines of the run's base-tree manifests (package.json, Cargo.toml, pyproject.toml; names only, lockfiles never) and gives them to the POL-2101 substance judge as fenced data; the substance note now says logic that uses only the standard library and the listed dependencies, and rebuilds none of what they provide, is KEPT citing the changed file. A rebuilt built-in still BREAKS the rule, an uncitable KEPT is still dropped, and councils and BROKEN handling are unchanged. No rule, skip or waiver changes.
- **A carried review decision is keyed to its tree and its step (core#2256, Refs core#2230).** A review item landed as carried is honored only while that same step reviews the very tree it was ruled on (a rework, rewind or new commit voids it: request changes clears it), and a step re-raising it on that tree is not failed again. Another step's landing (test, security review, QE acceptance) reaches a later step only as same-tree information to report on, never a ruling: QE stays independent and its verdict is never changed by it.

- **The generated local-backend key variables reach no child process the engine starts (Refs core#2227, core#2253).** Crew resolves a keyed backend's key from the OS keychain into the daemon's environment as `WICKED_LOCAL_KEY_<NAME>_<digest>`, where the in-process engine reads it (`key_env`, core#2204). `HardenedCommand::hardened()` now removes every variable with exactly that prefix from what a child would inherit, unconditionally, like the other engine-internal removals; the engine itself keeps reading it. **Known limit (core#2253, W8-10):** a `key_env` the operator names freely (`VLLM_API_KEY`, the documented file example) is not removed: the engine has no list of those names at spawn time, so such a variable set in the daemon's own environment is still inherited by engine children, including the indexer's git subprocess. Use crew's keychain reference (the prefixed variable) for a key until that is fixed. Test: a prefixed variable is absent from a hardened child and a lookalike name survives; it takes the env lock and restores its variables even if an assertion panics.

- **Local models reach pi too, with a status for every backend (Refs core#2204).** A backend may list the CLIs it
  serves, `seats = ["opencode", "pi"]` (default `["opencode"]`, so every earlier file means what it did), and the
  wires it speaks, `wires = ["chat"]` (default; opencode and pi need `chat`, else `wire_missing:<cli>:chat`), and a
  `[defaults]` table gives a default model per CLI (`pi = "ollama/qwen3-coder:30b"`; `opencode` there is the
  top-level `default`). pi gets the backend as a `models.json` provider at its gateway listener (`openai-completions`,
  the unit's key in a header); its default is a per-execution `--provider/--model` (nothing outlives a declaration in
  a reused seat home), and a model the unit's own arguments chose wins. A listener admits only the unit keys of the
  CLIs it serves and the engine has admitted (`opencode`, `pi`): codex, claude and copilot declared on a backend are
  named in its status (`cli_not_admitted:<cli>`) and get no key. Each gateway provision records what it did with every
  backend (`routed`, with notes, `host_unresolved`, `key_missing`, `not_served`: fixed words and names, never a value),
  kept in the gateway config. The launcher's roster names each served CLI's models in `local_models` and adds
  `local_cli_proof` (`proven` or `unproven`, about the CLI's local adapter and never a backend's reachability, which its status reports; only opencode is `proven` until pi passes the fresh-daemon live proof).
- **agy (Google Antigravity) is an official work seat (core#1103).** The registry now admits it as a WORK seat
  (`seat_eligible_for_work = true`, a creator seat on the OS-sandbox floor like codex and copilot). It is NOT a
  council or judge seat yet: `enabled_for_council` stays false for answer-only turns (ballot, judge, validator,
  triage, tool-less) until agy has a read-only lever, because the container floor grants it
  `--dangerously-skip-permissions` on every turn kind and nothing can deny its writes. Council and judge duty
  follows in a later change. The container carrier, the Gemini API-key sign-in and the gateway route had already
  landed (core#1049, core#1051). Governance names no model.
  - **Routing.** `distribute::eligible_seats` seats agy only when the launcher reports it usable (signed in);
    with no reading (unproven) or a signed-out one it is never seated. A failover or reassignment never moves
    work onto an agy seat (the session holds no health reading), and the triage judge pool never holds one.
    Every other seat keeps "no reading means usable".
  - **A soft-denied turn is not done.** Headless agy soft-denies an action it was not granted and exits 0 with a
    `SUCCESS` result; a result that lists `denied_actions` now settles as not done and names the denial.
  - **What agy has no lever for.** agy has no read-only mode, so a read-only turn relies on the floor: Landlock,
    the gateway as the only egress, and a judge's throwaway view whose writes are never written back. The host
    floor has no grant and no confinement: governed agy refuses there, and the council dispatcher runs plain
    `agy -p`.
  - **Proof.** Goldens: the registry record's headless argv through the real dispatcher
    (`an_agy_seat_runs_headless_with_p_first`), and real agy 1.5.30 signed-out and tool-denied captures through
    the stream adapter. There is no signed-in run yet: the operator signs in with a Gemini API key, then one
    governed unit on agy. A user registry can bench agy with `seat_eligible_for_work = false`; an override that
    omits the flags inherits the work-only state. The container pin stays agy 1.4.2.


- **Governance events can land on the team's Postgres store (Refs crew#2155).** The emit seam wrote only to SQLite, so in a team profile every conformance claim, phase transition and rule event sat on one machine's disk. A `postgres://...?schema=` value of `WICKED_ESTATE_DB` now works through the engine's own `AnyStore` opener. In a daemon (one that names an outbox with `WICKED_APPS_EMIT_DEADLETTER`) an event bound for Postgres is first appended to a local queue (`emit-queue.ndjson`, beside the outbox) and a drain thread delivers it, so no emitting thread ever waits on DNS, TCP, authentication, SQL or a lock. An unreachable store leaves the queue growing and the drain retrying (1 s doubling to 60 s, not shortened by new events), never an event lost: a pass owns the file it moved aside, finishes leftovers of an interrupted pass first, stops at the first store error, and deletes its file only after every refused record is back in the queue; a record the store refuses 8 times, a line that is not a spool record and a line that is not UTF-8 go to the dead-letter outbox. The drain thread restarts if it dies, wakes by itself every minute, and `Core.spawn` starts it for what a previous run left. A short-lived process with no outbox writes synchronously and spools on failure. Every spool record now carries a unique `event_id`, and the node id is built from it on every path (direct write, queue, replay), so a retry never duplicates and two hosts' identical events never collapse; a queued event is stored without replay markers. `Core.eventStoreCount` and `Core.replayEmitOutbox` take a Postgres spec, and the new `Core.copyGovernanceEvents(fromDb, toDb, dryRun)` copies a local store's events to the team store keeping ids (safe to repeat, never changes the source; an event whose id the target holds for a different event is kept under a derived id). Live event ids now also carry a per-process tag, so a SQLite store's new ids are longer; SQLite behaviour is otherwise unchanged.
- **A review item landed as carried stays carried (core#2230).** Landing a review over carried items records each item's identity (its number, the checklist criterion and the intent amendments it was judged under). When a later step sends the build back and the same review runs again, those items re-raised are a note on the unit, not a FAIL, and the reviewer's brief lists them as decided. A new item, or the same item after the criterion or an amendment changed, still fails the unit.
- **QE evidence is told to seats as a skill, not a shell command (core#2228).** The QE step's directive named `wicked-garden-qe` as something to "run"; a reviewer or executor seat took that literally, got exit 127 and failed the QE-evidence item, round after round. It now says to use the skill, and a QE redo is not offered again when the same missing-command cause (exit 127, command not found, not installed) already recurred on the tree: the gate names the cause once and leaves fixing it or skipping QE with a reason.
- **The install step of an editor-plugin or MCP-server job gets its unit capability (crew#2169).** The crew-tool channel (`WICKED_MCP_TOKEN` with `WICKED_CREW_URL`) now also arms the one Tool unit that runs a preset's real install command (the consented install, never its dry-run) in an `editor-plugin` or `mcp-server` run. Every other Tool unit stays unarmed. Without it the install step reached the daemon with no credential and was refused with HTTP 401 under required auth.
- **A prose line that starts with the word SCOPE no longer forces a plan-approval gate (core#2211).** The PA's scope answer is read strictly: a line counts only when what follows `SCOPE` is a JSON object. A prose line such as `SCOPE edits: ...` is ignored and named in the reason if no valid line follows; a line that is `{`-led or valid JSON of another kind (`SCOPE ["a"]`, `RISK 90`) is still malformed, and no valid line at all still fails closed at 100; the reason quotes at most 3 ignored lines, 200 characters, without backticks or control characters. The scope step's instructions now tell the planner that no other line may start with the word.
- **A Copilot creator can edit in a container-floor run, and a seat whose tooling is denied is replaced
  (core#2210, core#2212).** The engine recognised a seat binary only when it resolved on the daemon
  host's `PATH`. Under the container floor the binary lives in the seat image, so on a host with no
  `copilot` the creator launched without `--allow-all-tools` (copilot's own approval gate answered every
  edit and shell write with "no interactive user response was available") and a Copilot judge got no
  `--deny-tool write` lever. A bare `copilot`, `codex` or `pi` the host cannot resolve is now read by
  its name when the unit runs in a seat container; the host floor is unchanged. A copilot transcript
  with three or more of those framed denials (a creator that could not write, an evaluator or judge
  that could not run its tooling) is now a seat failure, even when the seat then wrote a verdict: the
  seat is benched for the run (`approval_unavailable`) and the unit fails over to another seat, with no
  failed review round, retry or human gate for a seat limitation while another eligible seat exists (with
  none left, the run escalates as for any exhausted roster).

- **Local models for governed seats (core#2204).** The operator declares OpenAI-compatible model
  servers (Ollama, LM Studio, vLLM, llama.cpp) in a TOML file named by `WICKED_LOCAL_MODELS_FILE`.
  Each backend has a name, a base URL as it works on the daemon's host (`http://127.0.0.1:11434/v1`)
  or an in-cluster service (`http://<svc>.<ns>.svc:<port>/v1`), a model list and, optionally, a
  key named by reference (`key_env`, the name of a daemon env variable). A file that writes a key
  inline, under any credential field name, is refused whole, and no error or warning repeats a
  value from the file (a backend is named by its position). A Service that maps its port to another
  pod port declares `target_port`, the port the gateway's egress admits. The gateway serves each
  backend on its own listener (4100-4115), which it keeps while it stays declared: an OpenAI route
  proxied to the backend that admits only the inference and model-list calls (a server's admin
  API, such as Ollama's `/api/delete`, is refused at the gateway) and only opencode units' keys,
  with the broker's key sent for a keyed backend and nothing the seat sent as a credential going
  upstream. A host backend is reached at the address
  the gateway resolves for the host (no container alias is assumed). The backend's address appears
  only in the gateway's egress policy, which every provision recomputes from the current
  declaration: a removed backend loses its listener and its egress rule, and a refused or
  unreadable file serves no local backend at all (the brokered routes are untouched). A seat's only
  peer is still the gateway. opencode's brokered
  `opencode.json` gets each backend as an enabled `local-<name>` provider (opencode's bundled
  OpenAI-compatible provider, so nothing is installed at run time), selectable with `-m`. The
  governance document (`OPENCODE_CONFIG_CONTENT`) is unchanged. An opencode seat with no sign-in
  runs on the local backends alone, and an expired or unreadable sign-in still refuses. A unit's
  gateway evidence names the backend (`local_backend`) beside the model, by the name the gateway's
  own record carries for the listener that served the request (whatever its upstream was then),
  its launch receipt calls the provider `local:<name>`, and the roster lists opencode's `local_models`. Two backends at
  one address are refused. Proven live on Rancher Desktop with the seat's opencode 2.0.25.
  `host.docker.internal` does not resolve on a macOS host running Rancher Desktop: write the host's
  own `127.0.0.1` URL.
- **Sign-in: a login container says what it is doing, and names a vendor it cannot reach.** claude's and copilot's login container sign-ins now first print `wicked: starting the <cli> sign-in in its login container (checking that it reaches <host>)`. Then a bounded check (`curl -q -I -m 10`: no curlrc, headers only, any HTTP answer counts) tests that the container reaches the vendor's sign-in host (platform.claude.com, github.com). Only a network-level failure blocks: when the DNS lookup fails, the connection is refused or unreachable, or nothing answers within 10 s, the terminal names the failed step with the settings to check (network policy, DNS, proxy, CA), and the CLI never starts. A TLS or certificate failure does not block, because behind TLS inspection the CLI may trust the proxy's CA through its own settings (claude reads `NODE_EXTRA_CA_CERTS`, curl does not): the terminal prints one wicked warning and the CLI starts. Any other curl failure counts as reached. Ingest then reports `the <cli> login container could not reach <host> (...)` instead of a bare "signed out". A terminal that attached is never blank, so crew's no-output bound can tell a terminal that never attached apart from a slow CLI. An image without `curl` (an operator's base) skips the check. Known limit: a proxy that answers DNS but silently drops the vendor host is reported only after the 10 s timeout, by name. Refs core#2202.
- **Team mode: the engine's host judges recall team memory through crew's estate relay, with no
  password.** On a daemon whose memory, knowledge or xedge store is on Postgres, the agent gate judge,
  the steering-rule judge, the triage judge and the plan-gate send-back turn (ungoverned one-shots on
  the host floor) now get a recall channel. They get a capability token and the broker URL, bound to
  the asking run's project and repo, plus `WICKED_ESTATE_BROKER=1`, so garden's estate shim sends
  their memory, knowledge and rules reads to crew's estate relay, the route a governed host seat uses.
  The token is recall-only: the engine denies every other brokered call under
  `engine:mcp-recall-only` before it opens a store, and records no claim for it (crew's broker still
  logs the refused call in its own call record). An ask, the output gate and a boundary escape refuse
  it as an unknown token. The launcher revokes the token when the judge process has exited and its
  output is drained; a descendant that leaves the judge's process group and keeps its output open
  holds the token live until it closes (a known limit). The token is cut from the judge's output. No
  password reaches a judge in its environment, its argv or its pins. With no broker URL the judge
  gets no channel, says so on stderr, and its memory calls fail visibly as before. Local (SQLite)
  mode is unchanged (core#2189).
- **Team mode: a Postgres memory, knowledge or xedge pin reaches a host child without its
  password.** When the daemon's `WICKED_MEMORY_DB`, `WICKED_KNOWLEDGE_DB` or `WICKED_XEDGE_DB` (or a
  command's own value) is a `postgres://` spec, every host child the engine starts gets that spec with
  the password removed (the userinfo password and any `password=` or `sslpassword=` parameter; host,
  database and schema kept). That covers commands built with `hardened()`, terminal (PTY) children
  and minimal-environment children (validator scripts, jailed Tool steps). A spec that cannot be
  split cleanly is handed by its scheme only, and a Postgres pin that is not UTF-8 is not handed. The
  daemon's own `PGPASSWORD` never reaches these children, so one reaches the team store only from the
  host user's `.pgpass`, or fails at authentication. It never falls back to `WICKED_HOME`'s local
  stores. A governed host seat with its MCP channel to crew armed also gets `WICKED_ESTATE_BROKER=1`,
  so garden's estate shim relays those reads to crew. A governed host seat with no MCP channel is not
  launched: the step fails and names the reason. A container seat gets none of the three pins, as
  before. A local SQLite pin is inherited as before (core#2174).
- **Governance: fan-out manifests, retire receipts and their output never hold a URL-form store
  password.** `rules fanout` records every enforcement, discovery and knowledge target given as a
  URL without its password, and prints the crew URL the same way. `rules retire` records each lane's
  URL target without its password and prints it by its scheme only, whatever an older manifest
  recorded. A note that still holds a
  password in another spelling is withheld. `rules relink`, `rules eval` and `seat-image` name a
  Postgres store by its scheme only, and `rules eval --import` refuses one. These commands open
  their stores as SQLite files, so a Postgres target still fails; only what they record and print
  changes (core#2178). Known limit (W5, not filed): a key/value DSN (`host=... password=...`) is
  not a URL, so it comes back unchanged and a manifest or receipt keeps it as written, password
  included. A domain pin written that way is not a Postgres pin either, and a child keeps it as a
  local pin. estate opens such a spec as a SQLite file path, never as Postgres.
- **Team mode: a relaunched run is never finished by its earlier life's held dispatch.** A mapping
  run held for its team graph's write lock, cancelled, and launched again under the same id before
  the next retry tick could be marked Completed with no work. The launch now drops this daemon's
  held dispatches of that id, as it drops the earlier life's dispatch probes (core#2190).
- **Team mode: each statement of a team graph read is bounded on the server.** The estate crates
  now build from estate main 2b679442 (was 1824c6ee); requirements stay 0.40.0. Each statement of a
  read-only Postgres store now runs at most 30 s on the server, or less when the connection sets a
  lower `statement_timeout` (the lease check's own read keeps its 10 s). Writers keep the
  connection's default. crew's native reads of a team graph (`repoGraphIndexed`,
  `getRequirementsGraphForRepo`, through `open_graph(spec, write=false)`) stop at the first store
  error, so on a store that stalls, the first cancelled statement ends the call with an error
  (estate#753, for wicked-crew#2131). The bound is per statement, not per call. A call can still
  take the statements that answered, up to 30 s waiting for a connection, one cancelled statement
  and its client work. A slow store that never stalls is not bounded per call, and a server-side
  timeout cannot fire on a dead network. Known limit (estate#753, W4): a long whole-table read on a
  read-only store (`all_nodes`, `all_edges`, which ranked symbols read through), or a reader queued
  behind a schema-upgrade table rewrite, can now fail at 30 s where it used to finish.
- **Team mode: a mapping run held for its graph rides out a store error.** While a run's dispatch
  is held for its team graph's write lock, a re-take that gets an error back from the team store
  (the lock or lease ask, or the provenance read, failing) holds it again instead of failing the
  run, and shows it waiting for its store (the frame never names the store). If the store has not
  answered for 60 s, the run fails as before. An ask or a read the store does not answer in time
  (10 s for an ask, 12 s for the read) still fails the run, so a silent store holds up the engine
  once per run, not every few seconds. A lease taken whose read then fails is dropped. A first
  re-take's store error still refuses the run (core#2191).
- **Team mode: a host seat reads its team graph through crew's estate relay.** A governed host seat
  whose repo graph is a Postgres team graph never gets `WICKED_ESTATE_DB=<spec>` or the team store's
  password. With its MCP channel to crew armed it gets `WICKED_ESTATE_BROKER=1`, so garden's estate
  shim relays its graph reads to crew; crew serving a team graph from the relay is a separate crew
  change. With no broker channel such a seat is refused before it starts, with the reason, so it
  never reads a local graph instead. A file graph is handed as before (core#2173).
- **Team mode: a mapping run is no longer failed because a writer holds its graph.** When a run
  takes its team graph lease again (at boot, once its worktree is ready, or on resume) while a
  writer holds the graph's write lock, the run is no longer failed or refused. The writer can be a
  bound Tool step such as `domain-run`, or a base index on this or another daemon. The run holds
  no lease meanwhile: its next unit's dispatch is held, a `teamGraphLeaseWait` frame says it is
  waiting (again every 30 s), and the engine tries the lock again every 5 s (only tries it; nothing
  queues for it, so a train of writers can keep a run waiting). The unit dispatches once the lease
  is taken. A graph that moved off the run's base, or is dirty, is still refused, and the run fails
  with the reason.
  - Each statement of the lease's provenance read is now bounded on the server
    (`statement_timeout`, 10 s). A check stops waiting for the read after 12 s; the read's thread
    can run on until its statements end on the server, and a server that stops answering
    altogether is not bounded on the client.
  - Each store ask of a lease check is bounded: a lock ask 10 s once the team store's pool is open
    (taking a connection from it included), a hold's liveness 5 s, a provenance read 12 s. They run
    on the actor thread. Two waits fall outside the 10 s: the first ask in a process opens the pool,
    which can take up to the pool's 30 s connection wait; and a refused or failed ask closes its
    connection gracefully after the deadline, which a server that stops answering can hold up. A
    retry that finds the writer still there makes one lock ask; a dispatch that takes the lease
    makes at most five asks (about 50 s, only on a store that slow); the fold check makes two
    (about 17 s).
  - Refusals name "this or another daemon" (core#2182).
- **core-ts `repoGraphIndexed(repoRef)`: whether a repo's code graph has been indexed, by the
  engine's own rule.** It resolves to a string, the JSON literal `"true"` or `"false"`, which the
  caller parses (the string `"false"` is truthy in JavaScript; the declared type is `Promise<string>`).
  A local graph is a regular file under the live root, and a team graph is a schema that opens and
  holds an indexed repo. It rejects for an unknown repo, when a team graph cannot be read (a
  connection, password or build failure), and for a team-mode repo with no graph handle (no remote, or
  a store URL the engine refuses), so a rejection means "cannot tell", never "not indexed". Crew asks this for a team spec instead of testing
  it as a file, which a team spec never is (core#2173).
- **Team mode: each repo's code graph is a schema on the team store.** When `WICKED_STORE_URL` is a
  `postgres://` URL, a registered repo's `code_graph_db` is the store URL without its password plus
  `schema=`, named from the repo's `repo_key`, so every daemon on that database shares one graph per
  remote. Onboarding, the launch-time base index, the checkout re-index, scoring, the graph browser
  and `wicked-core domain-graph` read and write it there. The indexer and any Tool step bound to it
  get the password as `PGPASSWORD`; `hardened()` strips `PGPASSWORD` from every other child. A repo
  with no remote gets a `team_graph_no_remote` finding and no graph; a team graph keeps no snapshot at
  a run's base. Only `postgres://USER[:PASSWORD]@HOST:PORT/DB[?schema=…][&sslmode=…]` (or
  `postgresql://`) turns team graphs on: any other Postgres URL (no user or port, a password in the
  query, another parameter, whitespace) is refused whole, with a `team_store_unusable` finding. A
  daemon writes a team graph only while it holds that graph's advisory lock on the team store, so two
  daemons never index one graph at once (a Tool step bound to the graph holds it for the step's
  life), and a domain mapping's hold on its graph at its base is a shared lock there too, so no
  daemon moves the graph off a base a run on another daemon maps at. No path takes that hold as
  live from the daemon's memory: before each unit, before a unit's result folds and before a Tool
  step bound to the graph, the run asks its hold's own session whether the store still grants it
  and checks that the graph stands at its base (indexed there, not marked not-a-base), and a hold
  the store ended (a restart, a dropped connection) fails the run with the reason. A mapping run
  with no hold takes one, under the graph's write lock, before its unit is dispatched (core#2182);
  a unit's result that arrives while its run holds none fails the run. A lost hold is taken again
  only under the graph's write lock. Local mode is
  unchanged, except that a mapping run whose repo cannot be read is now refused (core#2173).
- **A repo registers with its remote.** `RepoEntry` gains `git_url` and `repo_key`, persisted and absent on the wire when unset. A caller gives them together (core-ts `registerRepo(name, rootPath, remote?: { gitUrl, repoKey })`, CLI `register-repo --git-url U --repo-key K`); a re-registration without them keeps the stored pair. The remote is stored without its credential, and only in a shape crew can key: an `https://` or `ssh://` (`git+ssh`, `ssh+git`) URL loses its userinfo (an ssh URL keeps a plain login), query and fragment, and its host and path are checked; crew's scp-style `login@host:path` is kept; anything else (plain http, `git://`, a path, `file://`, a git remote-helper form, an `@` after a URL's host) is refused. No credential syntax survives; a secret typed where a host, port or path belongs cannot be told from an address. core-ts reads `remote` field by field, so a wrong-typed field is refused without quoting it. `repo_key` is the caller's canonical key for the remote (crew: `estateRepoKey`), checked (non-blank, no control character, at most 512 bytes) and stored as given; in team mode it will name the repo's code-graph schema. Nothing reads either field yet. Refs [#2173](https://github.com/mikeparcewski/wicked-core/issues/2173).
- **core-ts: estate's Postgres backend is built in.** `wicked-core-ts` always builds `wicked-core` with its `postgres` feature, so the addon opens a team daemon's Postgres store specs instead of refusing them as "built without the `postgres` feature". Dev builds, this repo's CI, crew's CI (which builds the addon from core main) and the npm release all build the same shape; there is no flag to leave it out. The release workflow builds the `wicked-core` hook binary with `--features postgres` too. The root crate still defaults to no features, so a local `cargo build --bin wicked-core` for team mode needs `--features postgres`. Refs [#2173](https://github.com/mikeparcewski/wicked-core/issues/2173).

- **Engine: wicked-estate 0.40.0 from one estate main commit.** The team-mode store API that the Postgres repo graphs need (`PgSchema`, `split_pg_spec`, `PostgresStore::open(url, &schema)`) is on estate main but not on crates.io yet, so both lockfile roots (the root `Cargo.toml` and `crates/wicked-core-ts/Cargo.toml`) patch every `wicked-estate-*` crate to one estate commit. The patch blocks are removed once estate publishes. A Postgres estate spec opened by `open_store_any` must now carry exactly one `?schema=`; estate refuses one without it before connecting. A store opener's error, and the engine's own lines about its store (the open failure, the input-governance-off notice), no longer repeat the spec: a URL is shown by its scheme only, since it can carry a password. The release check that both lockfiles embed the same estate now compares each crate's source as well as its version. Refs [#2173](https://github.com/mikeparcewski/wicked-core/issues/2173).

- Seats and every engine child no longer inherit the daemon's `WICKED_STORE_URL` or `WICKED_RUNTIME`. In team mode the store URL is a `postgres://` URL that carries the shared database's password, so every host seat and engine child (Tool steps, the indexer, the vault CLI) could read it, and garden's estate shim treated it as the seat's graph. Crew's `WICKED_RUNTIME=team` also made estate builds that still read it prefer that URL over the graph the engine pinned, and made wicked-ledger and wicked-vault refuse to run. Both names are now on the `hardened()` strip list. PTY children (operator terminals and session-runner seats) are built by `portable_pty`, which copied the daemon's whole environment past `hardened()`; they now drop the same list. Container seats were not affected (they receive only named variables). Refs [#2172](https://github.com/mikeparcewski/wicked-core/issues/2172).

- **core-ts 0.18.11** — 2026-12-09. Run QE acceptance cases against a server started by the engine.

  The acceptance workflow requires **wicked-garden 12.75.0 together with wicked-core-ts 0.18.11** and a configured Kubernetes container floor. Upgrade the running product after both packages are available. This completes the execution behind the acceptance interface and records introduced in 0.18.10. Refs [#2109](https://github.com/mikeparcewski/wicked-core/issues/2109).

  - The engine starts the application from the work being reviewed and runs the declared HTTP acceptance cases in a separate container in the same pod. Cases reach the application over loopback; their container has no source checkout, shared writable files or shared process namespace with the application container.
  - Check each case's actual test output. A zero exit alone is insufficient: no registered test, incomplete results, skipped tests, todos or cancellations cannot count as a pass. The engine supplies the results to the existing acceptance record and review gate.
  - Check passing cases against fixed responses after stopping the real server. The engine first substitutes a server that answers every request with status 200 and fixed text, then uses a 500 response when needed. A test matched by its unique, stable name that passes against both makes its case defective. Matching tests by name allows different assertions in one case to reject different responses. These checks help detect weak cases; they do not replace review of the assertions. [#2143](https://github.com/mikeparcewski/wicked-core/issues/2143).
  - When the run's pod quota refuses the acceptance pod, wait for headroom for up to 15 minutes within the pass's remaining budget, with progress in the live output. Retry admission when possible. Persistent refusal remains missing execution, with the cluster's reason retained. [#2149](https://github.com/mikeparcewski/wicked-core/issues/2149).
  - Bound exit-status reads to a small regular file and refuse links. This also protects the existing checks floor from a substituted or unbounded status file.
  - Add opt-in cluster regression tests for HTTP loopback, case isolation and quota-refused startup, plus a host test for cleanup of separately grouped child processes.
  - Run the declared cases of a package that has a `package.json` but no lockfile, such as a newly generated project. Before installing, the engine resolves a lockfile in a separate install pod with network access, using a fixed `npm install --package-lock-only --ignore-scripts --allow-git=none --no-audit --no-fund`. That step reads package metadata from the npm registry, or from the registry the package's `.npmrc` names. It can also download and unpack, without running them, packages that bundle dependencies or ship a shrinkwrap, and URL tarball dependencies. No lifecycle script runs. Git dependencies are refused before anything is fetched, and the engine pins npm's settings over the package's `.npmrc`. The engine then checks the generated lockfile as it checks a committed one and fills `node_modules` with the usual `npm ci` from it. The lockfile exists only in the install pod's copy, never in the reviewed tree or the worktree. It is reused for the same tree within a run. An acceptance `dir` of `.`, `./pkg` or `pkg/` is now read as the root or `pkg`. Previously, the acceptance install ran `npm ci` with no lockfile, npm refused, and every declared case was reported as not run (infrastructure). The repository checks are unchanged: a package without a lockfile still runs them on the host floor. Refs [#2159](https://github.com/mikeparcewski/wicked-core/issues/2159).
  - Give a build seat the `node_modules` of a package that has a `package.json` but no lockfile, such as a newly generated project in a subfolder or at the root. The seat gets a read-only `node_modules` installed from the same lockfile the acceptance floor resolves for that tree (the same fixed resolve, check and fill, reused within the run). The resolved lockfile exists only in the install pods' copies, never in the seat, the reviewed tree or the worktree. Previously, a subfolder package with no lockfile got no `node_modules` in the seat and a root one was skipped as "no package-lock.json to install from", so the builder could not run its tests. A resolve that fails, a resolved lockfile with a git dependency, or, for a package with no lockfile, a `node_modules` the repository does not ignore or a package config that does not parse leaves only that package unfilled, with the reason in the seat's dependency note. A package with no lockfile is never resolved inside a pnpm or yarn project, never replaces a locked package it contains or sits in, and after the root, locked packages are filled first within the 8-package limit. The repository checks are unchanged. Refs [#2162](https://github.com/mikeparcewski/wicked-core/issues/2162).
  - Let a copilot QE reviewer in a seat container record its verdict. copilot checks every path a command names against its working directory, its temporary directory and the directories it is given, and a seat with no person to approve is refused. The reviewer's ledger write names the image's wicked-ledger under `/opt` and its staging directory, so every write was refused and the verdict was lost. A copilot unit that carries the run's QE ledger is now given `/opt` on the engine's own seat image (read-only in the seat) and its notes directory. Before this, the copilot reviewer could not write its verdict, and the QE review was invalid. No write-granting flag is added, and the read-only posture of the reviewed tree is unchanged. Refs [#2161](https://github.com/mikeparcewski/wicked-core/issues/2161).
  - Let a copilot QE reviewer in a seat container record its verdict inline. In rig run 3bb4a318 the reviewer judged PASS but recorded nothing, for three reasons:
    - Its staging directory did not exist in the seat: the engine created it only after the container had copied the notes directory in.
    - Its file tools are refused under the read-only posture.
    - copilot refused, as paths outside its directories, both its inline ledger write and its look-up of garden's qe helper directory.

    The engine now creates the QE unit's staging directory before it chooses the floor. In a seat container a copilot QE unit is also given garden's `scripts/qe/lib` from the handed snapshot, beside `/opt` on the engine's seat image and its notes directory. The reviewer brief now tells every reviewer to run each ledger snippet inline with `node --input-type=module -e`, which finds the ledger through `$WICKED_QE_LEDGER_DIR`, and to write no file, instead of staging a helper file. No write-granting flag is added, and the read-only posture is unchanged. Refs [#2161](https://github.com/mikeparcewski/wicked-core/issues/2161).
  - Deny an attempt whose repository checks could not start for a reason other than a missing OS write boundary, such as low disk. When an attempt changed the tree and the checks floor refused to start for an environment reason (for example under `WICKED_FLOOR_MIN_FREE_GB`), the gate now denies with the floor's own reason ("repo checks floor could not run: ..."), and the run waits at the existing gate whose only answers are retry or stop. Previously the default floor read any refusal as a missing boundary and disclosed it instead of denying, so the attempt passed on its other checks, such as the pinned evidence check ("the run left a change in its worktree"), with no repository check run and nothing on the gate record (`floorNote: null`). In the run that found this, the unit's checks had failed on the attempt before. On the default floor, a missing OS write boundary is still disclosed rather than denied, and beside a pinned validator the gate's `floorNote` now names it. Refs [#2164](https://github.com/mikeparcewski/wicked-core/issues/2164).

  - **Known limits:**

    - Negative controls do not establish that every assertion is strong. A loose check can reject the fixed text while still accepting a plausible wrong application response; review the full case text. Cases deliberately written to recognize the controls can also evade them.
    - **Correct cases can become INCONCLUSIVE (accepted risk score W12, explained in #2156).** If passing tests cannot be matched because names are duplicated or change across control runs, or control output reaches 64 KiB, the engine records an unproven control and turns a reviewer PASS into INCONCLUSIVE. A correct case may need a redo with unique names and less output. A weak case in this shape is also inconclusive rather than named defective. This limitation was accepted for this release. [#2156](https://github.com/mikeparcewski/wicked-core/issues/2156).
    - Quota refusal during image or cache preparation remains immediate. Persistent contention after the wait still requires a redo or new run; the wait provides no fairness between competing pods. Node pressure can leave an admitted pod pending instead of producing a quota refusal.
    - Acceptance execution needs the container floor. Explicit sandbox mode and non-Unix hosts report that the cases did not run. At this source cut, completed macOS Rancher Desktop live checks cover loopback execution, isolation and quota refusal. Live proof of the negative controls, their in-pod home/temporary-directory cleanup and quota-headroom recovery is still pending, as are live Linux cluster coverage and certification using both published packages.
    - Cancellation and the pass deadline do not interrupt image/cache preparation or an in-flight pod-start attempt. These operations retain their own bounds, and cancellation or an expired budget takes effect when they return. A retry can begin up to one stop-check interval (250 ms) after its wait window ends.
    - Rebuilding a mutable image tag during loading can leave an out-of-date cache entry. Use stable image identities for repeatable starts. A reviewer failure can also remain beside a missing-execution result and cause an extra rework round.
    - Readiness probes IPv4 loopback; a server listening only on `::1` does not become ready. Preparation errors containing `exceeded quota` can also be classified as a quota refusal, so inspect the retained reason.
    - Each control starts with the case container's home and temporary directory emptied. A cleanup failure makes execution inconclusive; an interrupted cleanup also prevents later controls in that pod. State left in the small exit-status directory, or a surviving case process holding a stub port, can still affect a control.
    - A server process that survives the stop makes the controls inconclusive. If kubectl hangs during control cleanup, bounded reap reads can take about 90 seconds beyond the pass budget; this bound has not been measured on a cluster.
    - The acceptance record retains bounded tails of the real case's output, without complete-log references or the controls' output. A process crash can leave an acceptance ConfigMap behind until the run namespace is removed; normal completion and handled failures clean it up.
    - Without a committed lockfile, dependency versions are whatever the registry resolves when the run first installs that tree, so two runs can test different versions. When the resolve fails, including on a git dependency anywhere in the tree, the cases are reported as not run (infrastructure). The reason appears as the floor-preparation reason. A workspace member without a lockfile of its own is not resolved; npm resolves it at the workspace root.
    - In the build seat, a test that starts a server can still fail with dependencies present: the seat's sandbox denies `listen` (seen in the run that found #2162). The floor runs such tests; the seat sandbox is unchanged. Outside pnpm and yarn projects, each subfolder `package.json` with no lockfile, such as a test fixture, is resolved in its own install pod with network access when a seat starts, up to the 8-package limit; a resolve that fails is retried at the next attempt. A repository whose only subfolder packages are pnpm or yarn projects now takes one worktree snapshot before the seat learns there is nothing to fill.
    - On an operator's own copilot image (`WICKED_SEAT_IMAGE_COPILOT`), a copilot QE reviewer is not given `/opt`, which that image need not have.
    - On the host floor, a copilot QE reviewer is given none of these directories, because the floor cannot keep its shell from writing to them, so it cannot record its verdict and the review is invalid (never a false PASS). A governed copilot unit runs in a seat container instead. [#2169](https://github.com/mikeparcewski/wicked-core/issues/2169).
    - An empty QE staging directory is still not carried into a seat container, because the copy-in lists files and links only. The engine writes no placeholder file into it: the notes directory is writable by the worker and persists across redrives, so a write before the floor is armed could follow a planted link. With the inline-only brief, the reviewer should need no staging file; this is not yet verified, and a live run with a copilot reviewer will show it.
    - The container's directory flags have unit tests only. A live run with a copilot reviewer is still pending. [#2161](https://github.com/mikeparcewski/wicked-core/issues/2161).
    - A copilot (or any) reviewer reply that ends `VERDICT: FAIL` then `reason:` is still not recorded from the reply. With the path fix the reviewer writes its own verdict. A follow-up issue is filed.
    - A run stopped or cancelled before its checks start on a changed tree is now denied too, at the floor's usual gate rather than the retry-or-stop one, with the generic checks text, which mentions the OS write boundary; an unchanged rework that carried an earlier stopped floor already gave that text. [#2164](https://github.com/mikeparcewski/wicked-core/issues/2164).

- **core-ts 0.18.10** — 2026-12-08. An analyze job whose map fails its own review is reworked on its own instead of waiting for a person.

  Planned pairing: wicked-crew 0.27.2 (no Crew change is needed). Upgrade the running product after this release is published.

  - On a power run with no build step (analyze-codebase, map-requirements, plan, run-cost), a review's explicit `VERDICT: FAIL` with nothing else denying now sends the work back to the step that produced it, with the findings, up to the existing hand-off round limit. Before this, a correct FAIL of the map stopped the run at an escalation that only a person could clear: Retry re-checked the same map, and the offered send-back was refused. The escalation prompt now offers "request changes" only where the gate accepts it. [#2146](https://github.com/mikeparcewski/wicked-core/pull/2146); [#2145](https://github.com/mikeparcewski/wicked-core/issues/2145).
  - Engine groundwork for running a QE executor's acceptance cases (option E): the interface and the engine's acceptance record. Without the matching garden QE skills and the floor's acceptance pod, QE runs as before. [#2142](https://github.com/mikeparcewski/wicked-core/pull/2142), [#2148](https://github.com/mikeparcewski/wicked-core/pull/2148); part of [#2109](https://github.com/mikeparcewski/wicked-core/issues/2109).

  - **Known limits:**

    - **The rework still shows an escalation in the event record, [#2146](https://github.com/mikeparcewski/wicked-core/pull/2146).** The hand-off answers the escalation within milliseconds as `engine:power-handoff`, so the run's events carry `gateEscalated` and `awaitingHuman` without any decision by a person.
    - **Round limit, [#2146](https://github.com/mikeparcewski/wicked-core/pull/2146).** After the hand-off rounds are spent, or when a judge REJECT, a rule, a hold or a hook denial sits beside the FAIL, the run waits for a person as before.
    - **Marked producers only, [#2146](https://github.com/mikeparcewski/wicked-core/pull/2146).** Presets whose FAIL is the job's answer (validate-docs, the review presets) are not marked and keep their gate.

- **core-ts 0.18.9** — 2026-12-08. Preserve delivered work in supported same-run follow-ups and clarify report-judge instructions.

  Planned pairing: wicked-crew 0.27.2 or a later compatible patch. Upgrade the running product after both releases are published.

  - Keep the run's earlier delivered work in its diff when its pull request merges and a send-back adds a follow-up. The engine retains the base when main's new tip has exactly a tree the run previously delivered and the branch forks at that tip. This prevents the next tool step from seeing only the follow-up and refusing an MCP install plan with “touched 0” in that supported shape. [#2139](https://github.com/mikeparcewski/wicked-core/pull/2139); [#2131](https://github.com/mikeparcewski/wicked-core/issues/2131), W8.
  - Give a report judge one copy of the rubric and distinguish the report's `VERDICT: PASS` / `VERDICT: FAIL` format from the judge's own `PASS` / `REJECT` reply. This removes contradictory instructions that could reject a correct report. [#2141](https://github.com/mikeparcewski/wicked-core/pull/2141); [#2140](https://github.com/mikeparcewski/wicked-core/issues/2140), W9.

  - **Known limits:**

    - **Other changes on main, [#2138](https://github.com/mikeparcewski/wicked-core/issues/2138) — W4.** If another pull request lands beside or after the run's merge, the recorded tree may not match. The base then moves and the install plan can still refuse with “touched 0”. Start a new run for the follow-up. The refusal does not install the wrong server.
    - **Custom delivery scripts, [#2139](https://github.com/mikeparcewski/wicked-core/pull/2139) — W5.** A script that ignores `WICKED_DELIVER_VERIFIED_BASE` and rebases past it can leave unrelated changes between the pinned base and the branch head. Use Crew's delivery script, which refuses or re-verifies a moved base.
    - **Older sessions and revision runs, [#2139](https://github.com/mikeparcewski/wicked-core/pull/2139) — revision follow-up unverified.** Sessions without recorded delivery trees and revision runs retain their previous behavior. Only the last eight delivered trees are retained. Start a new run if a follow-up cannot establish the required match.
    - **Delivery proof, [#2139](https://github.com/mikeparcewski/wicked-core/pull/2139) — live journey unverified.** The engine integration tests use a real Git remote, and local Git tests cover merge, fast-forward, squash and rebase shapes. They do not demonstrate GitHub's merge output or a published end-to-end journey.
    - **Cited evidence, [#2141](https://github.com/mikeparcewski/wicked-core/pull/2141) — W6.** The judge sees at most twelve distinct citation references, with bounded source context and a shared 6 KiB cap. A report with more citations can be rejected for lines the judge was not shown.
    - **Judge diagnostics, [#2141](https://github.com/mikeparcewski/wicked-core/pull/2141) — W6.** Only 400 characters of the judge reply are retained, limiting diagnosis through the API.
    - **Confirmation and live proof, [#2141](https://github.com/mikeparcewski/wicked-core/pull/2141).** The confirmation call still carries no criterion, and reply parsing is unchanged. Route-shaped tests with a controlled judge do not prove unattended behavior with a live seat. A published replay remains required.

- **core-ts 0.18.8** — 2026-12-08. Revision delivery, shutdown, graph snapshots, independent review selection, writeback and shell/container corrections.

  Use wicked-crew 0.27.1 or later with wicked-core-ts 0.18.8. With Crew 0.27.0, a “Revise this PR” run on a PR that conflicts with main can remove main's files when it delivers. Publish Core first and upgrade the running product after both packages are available.

  - Recognize a running nerdctl engine and supply a compatible image-build context. [#2091](https://github.com/mikeparcewski/wicked-core/pull/2091); [#2092](https://github.com/mikeparcewski/wicked-core/issues/2092), W8.
  - Flush held output on the throttle clock and preserve the held tail on cancellation. [#2090](https://github.com/mikeparcewski/wicked-core/pull/2090); [#2061](https://github.com/mikeparcewski/wicked-core/issues/2061), W9.
  - Start conflicting PR revisions with a representable merge from main and check the resolution at delivery. Requires the paired Crew correction. [#2099](https://github.com/mikeparcewski/wicked-core/pull/2099), [Crew #2102](https://github.com/mikeparcewski/wicked-crew/pull/2102); [#2098](https://github.com/mikeparcewski/wicked-core/issues/2098), W8.
  - Check revised PRs before delivery even when the engine did not create a merge at launch. [#2112](https://github.com/mikeparcewski/wicked-core/pull/2112); [#2100](https://github.com/mikeparcewski/wicked-core/issues/2100), W8.
  - Drain shutdown output, expose an asynchronous shutdown result and let Crew await it before exit. [#2102](https://github.com/mikeparcewski/wicked-core/pull/2102), [#2106](https://github.com/mikeparcewski/wicked-core/pull/2106), [Crew #2111](https://github.com/mikeparcewski/wicked-crew/pull/2111); [#2101](https://github.com/mikeparcewski/wicked-core/issues/2101), W10.
  - Recognize a column-zero comment after a continuation inside the substitution walk. Two false-refusal forms remain below. [#2104](https://github.com/mikeparcewski/wicked-core/pull/2104); [#2103](https://github.com/mikeparcewski/wicked-core/issues/2103), W8.
  - Retain base graph snapshots so revision risk checks can use the run's base. [#2110](https://github.com/mikeparcewski/wicked-core/pull/2110); [#2093](https://github.com/mikeparcewski/wicked-core/issues/2093), W9.
  - Prefer an available independent judge over seats whose known provider history would reject approval. [#2116](https://github.com/mikeparcewski/wicked-core/pull/2116), [#2123](https://github.com/mikeparcewski/wicked-core/pull/2123); [#2105](https://github.com/mikeparcewski/wicked-core/issues/2105), W8.
  - Preserve a QE unit's result when a new temporary escaping symlink in its notes is omitted during writeback. [#2122](https://github.com/mikeparcewski/wicked-core/pull/2122); [#2121](https://github.com/mikeparcewski/wicked-core/issues/2121), W8.
  - Update a run's base after delivery rebases its work, so main's unrelated changes leave the run diff. The same-run follow-up limitation is disclosed below. [#2126](https://github.com/mikeparcewski/wicked-core/pull/2126); [#2124](https://github.com/mikeparcewski/wicked-core/issues/2124), W10.
  - Nerdctl custom seat bases use a registry digest instead of a local-only image tag when one is available (#2091, #1919). The configured name remains the fallback without immutable caching.
  - The substitution walk preserves shell word boundaries across continuations, distinguishes parameter expansion from comments and follows nested substitutions across continuations (#2104). The remaining comment false refusals are disclosed below.
  - Expand literal shell-write recognition across comments, ANSI-C quoting, quoted or escaped program words and double-quoted substitutions (#2089). Existing unresolvable-word refusals and container filesystem boundaries still apply.
  - Detect the supported conflict-separator remnant after both labelled conflict lines are removed (#2115, #2107). The remaining ambiguous and large-file cases are disclosed below.
  - Refuse an unobserved judge approval when the work providers were observed (#2129). This only partly addresses #2128; its unobserved-creator W10 residual remains open.

  - **Known limits:** Recorded W scores are severity × reach × introduced; W UNVERIFIED means that particular limit has no sourced score. Test gaps remain explicit.

    - **Nerdctl [#2091](https://github.com/mikeparcewski/wicked-core/pull/2091) — W3.** A remote BuildKit worker on another architecture can disagree with the inspected multi-platform image identity. Use a local worker with the intended architecture.
    - **Runtime detection, #2091 — W2.** A renamed nerdctl executable does not select the nerdctl path. Use the canonical executable name.
    - **Base image resolution, #2091 — W UNVERIFIED.** Short references can select the first usable repository digest. A base without a usable digest is built by name without immutable pinning and is not reused as an immutable base. Prefer a fully qualified digest reference. Repository-specific base overrides retain their existing pin behavior.
    - **VM context, #2091 — W UNVERIFIED; execution UNVERIFIED.** A VM-hosted nerdctl worker must see the host temporary context. This configuration has not been demonstrated. Make the path visible or use a validated local runtime; do not assume the VM setup was tested.
    - **Output tail [#2090](https://github.com/mikeparcewski/wicked-core/pull/2090) — W UNVERIFIED.** Campaign cancellation, fail-fast, rejection and governance refusal can leave output until the 500 ms window and the actor's next turn; an unfinished redaction line can await the worker result. A long actor command delays flushing. Some live consumers ignore post-terminal output. Consult the durable log after the worker finishes; immediate terminal display is not complete evidence.
    - **Explicit shutdown [#2106](https://github.com/mikeparcewski/wicked-core/pull/2106), [Crew #2111](https://github.com/mikeparcewski/wicked-crew/pull/2111) — W5 for the stuck-disk residual, superseding the older W10 description.** A disk that cannot drain before the barrier can still lose queued output on process exit; shutdown reports false. Inspect the warning and restore storage health. No wait can guarantee writing to a failed disk.
    - **Shutdown deadlines, same sources — W6 for delayed libuv resolution; W UNVERIFIED for a command exceeding the final bound.** The binding waits at most four seconds internally, but its promise can resolve later through a busy libuv pool. Crew uses a ten-second exit timer only when the binding is present; an actor still busy beyond the binding's wait can report false, and an unsettled stop reaches the exit deadline. Await explicit shutdown and retain warnings; allow work to finish before stopping where possible. The timer is not a wall-clock guarantee: synchronous conformance work precedes it and a busy JS thread can delay it.
    - **Other shutdown hosts, #2102/#2106 — W UNVERIFIED after the paired Crew fix.** Dropping the last handle only queues shutdown. A custom host that exits immediately without awaiting the explicit method can still lose its tail. Call and await shutdown. Multiple cores sharing one log root can conservatively report another core's loss; use separate roots. Per-run log order is preserved, with no promised order across runs.
    - **Shutdown coverage, Crew #2111 — W UNVERIFIED; execution UNVERIFIED.** The real binding is exercised through the Crew adapter, superseding #2106's earlier “no JS test” limit. A full daemon SIGTERM during a live run followed by durable-log inspection remains unproven. Complete that replay after the dependency pin lands; adapter tests do not substitute for it.
    - **Shell scan [#2089](https://github.com/mikeparcewski/wicked-core/pull/2089) — W5 each.** On the opt-in host floor, scan depth over eight, more than 64 KiB of bodies, a lone `)` in a `case` pattern, nested double quotes in parameter expansion, or unsupported ANSI-C escapes can leave literal writes unmodeled. [#2097](https://github.com/mikeparcewski/wicked-core/issues/2097) covers the case-pattern example; host-only `find` write actions remain [#2094](https://github.com/mikeparcewski/wicked-core/issues/2094), W5. Use the default container floor and its read-only mounts. Dynamically constructed commands remain subject to the existing unresolvable-word refusals.
    - **Shell comments [#2104](https://github.com/mikeparcewski/wicked-core/pull/2104) — W2 each; bare-comment form W UNVERIFIED.** A top-level continuation followed by a comment, and a second comment line after a continuation inside a substitution, can be falsely refused. A bare substitution in a comment can also trigger the older false refusal. Rewrite or separate that comment before retrying. The preliminary standalone harness stubbed the heredoc-script reader and predicted outcomes; the CI runs supply the actual regression evidence.
    - **Revision merge [#2099](https://github.com/mikeparcewski/wicked-core/pull/2099) — W UNVERIFIED.** Conflicts Git cannot represent in the prepared merge, including binary/rename/delete cases, start from the PR head with an explanation. The original marker-bearing merge remains in PR history and can affect per-commit hooks, analysis or bisect. Resolve the named conflict and inspect the history; final-tree cleanliness does not imply every historical commit is clean.
    - **Revision false matches, #2099 — W6 each.** An existing line beginning with `<` or `>` and the exact parent commit ID can cause a false refusal. A constructed two-parent base with the run's revision trailers can activate the revision check. Edit the coincidental line; launch an ordinary revision without fabricating those trailers. The initial conflict explanation is in files, commit text and the base-resolution note rather than an additional creator prompt.
    - **Older revision sessions [#2112](https://github.com/mikeparcewski/wicked-core/pull/2112) — W UNVERIFIED.** In-flight sessions created before `revision_of` was recorded keep the old merge-only gate. Relaunch after upgrading. A revised head already contained in main is treated as merged. Actor `WorktreeReady` persistence and the relaunch stub lack dedicated actor-level tests; the gate and plan carry-forward tests do not prove those paths.
    - **Conflict separators [#2115](https://github.com/mikeparcewski/wicked-core/pull/2115) — W5.** Editing both boundary lines while retaining the separator, or an exact extra separator on a side, can avoid detection. Text blobs over 32 MiB are not scanned. Inspect the complete resolution manually, especially large files.
    - **Conflict separator ambiguity, #2115 — W6 for coincidental headings and plain empty/blank sides; W4 for the diff3 empty-side false refusal.** Plain-style conflicts with an empty/blank side are not checked. A legitimate heading matching a boundary pair can be refused; a diff3 empty-side resolution can also match. Review the named file, then rewrite the coincidental heading or resolve manually.
    - **Conflict separator counts, #2115 — W UNVERIFIED.** Moving identical separator bytes elsewhere is not detected; deleting a pre-existing identical copy can hide a retained conflict. A new legitimate file containing both exact side lines can be refused. Inspect the full file diff, not only marker counts.
    - **Base graph [#2110](https://github.com/mikeparcewski/wicked-core/pull/2110) — W UNVERIFIED.** If the base graph was never current, including a failed extraction or another mapping base, no snapshot exists and risk checks fail closed. External writers outside the engine lock are not captured. Index the required base with the engine and retry; accept conservative review when no snapshot can be recovered.
    - **Snapshot lifecycle, #2110 — W UNVERIFIED.** Each distinct live base uses a disk copy subject to space/cap limits. A missing lease release can retain it until boot; unreadable startup session/repository records can defer garbage collection until re-index. Maintain capacity and retry indexing after the unreadable record is repaired.
    - **Snapshot readers, #2110 — W2 for full-suite floor; W3 for reader race.** A project-level graph floor can conservatively select the full suite. A check/open race during re-index fails closed. Accept the extra checks or retry after indexing completes.
    - **Judge selection [#2116](https://github.com/mikeparcewski/wicked-core/pull/2116), [#2123](https://github.com/mikeparcewski/wicked-core/pull/2123) — W UNVERIFIED.** Provider history can change; unknown shared providers are decided from actual receipts. Wrappers omitting the new provider-history hook retain the older two-tier preference. Forward all five hooks and check launch receipts. The stored-rule tests use a controlled runner, not external model executions.
    - **Unobserved creator [#2128](https://github.com/mikeparcewski/wicked-core/issues/2128), [#2129](https://github.com/mikeparcewski/wicked-core/pull/2129) — **W10 = 5×2×1; remains open**.** If an agent creator's provider was not observed, including supported host-floor work or an unreadable gateway log, an unobserved judge approval can still stand. Use an observed container execution with retained provider receipts and verify independence; do not infer independence from this approval alone. Human/library/tool-only work has no agent creator provider and is a different case.
    - **Reused approvals and other judges, #2129 — W5 each for reused POL-2101 rows and dispute/council checks; agent-verdict score W UNVERIFIED.** An old or unobserved POL-2101 row can be reused against later provider history. Dispute arbiters and council ballots do not enforce this observation check. Agent-verdict approval keeps its own observation rule. Require fresh observed evidence and inspect each approval path; the merged check does not cover them all.
    - **Writeback warnings [#2122](https://github.com/mikeparcewski/wicked-core/pull/2122) — W4 for an omitted/full-cap warning and extra truncation marker; W6 for a near-cap rule-check effect.** At the stdout cap, the omission note can be lost or cause an additional truncation marker; near the cap this can leave `STACK-CHECK` evidence unproven. Only the first twenty warnings plus a count are returned, while all are streamed/logged. Keep output below the cap and consult the complete run log.
    - **Other writeback limits, #2122 — W4 each for committed-then-unlinked escaping links and judge visibility; other boundaries W UNVERIFIED.** A link committed then unlinked before writeback is outside the new check. A judge reading deliverables/creator output may not see the unit's warning. Omitted links need deliberate host recreation where valid. Existing links changed to escape and committed escaping links still present refuse the whole result. Review the committed tree and unit/attempt log; do not treat omission as preserving the link. The pre-existing one-pass `fold` alias normalization is unchanged.
    - **CLI refusal framing, #2122 — W6 = 3×1×2.** Roughly nine warnings can push a CLI refusal frame beyond the 2,048-byte parse window, leaving an ordinary failure without quota/sign-in attribution. Read the original log, correct that refusal and retry. The codec/host-stub tests do not prove a live Landlock execution.
    - **Base update boundaries [#2126](https://github.com/mikeparcewski/wicked-core/pull/2126) — W UNVERIFIED.** Only delivery updates the base; an earlier manual merge can remain in the diff until then. Without a verified-base pin, automatic fallback recognizes origin HEAD/main/master. A PR merged during delivery or before a no-op retry can miss a lift; dirty work retains the original base until committed delivery. Commit and deliver, then inspect the run diff. These conservative paths can include main's work.
    - **Base-update documentation, #2126 — W4 = 2×1×2.** The internal comment describing `None` as only “branch did not move” is too narrow. Use the returned behavior and run diff when diagnosing it. A live MCP install-plan journey remains unverified by these unit tests.
    - **Container HTTP acceptance, #2109 — W9.** HTTP acceptance checks needing a loopback listener can remain inconclusive on container seats. Keep the result inconclusive with its cause and obtain operator judgment; another run on the same floor does not repair the restriction. The #2119 listener window and its introduced #2130 exposure are not included.
    - **Same-run follow-up delivery, #2131 — W8.** Re-delivery after a PR merges in the same run can exclude the run’s earlier commits from its diff and refuse MCP installation in a repository with several servers. Start a new run for the follow-up and inspect the selected diff/configuration. #2126 is included; #2133 is not.

- **core-ts 0.18.7** — 2026-12-05 — patch release on main 641a83d6. It carries 1 PR since 0.18.6: #2085 (part of #2084). #2083 is the 0.18.6 lockfile re-stamp. This is a patch, not a minor: the change is inside the engine's pre-deliver lift fetch (`src/deliver_lift.rs`), and the binding's TypeScript surface (`index.d.ts`) does not change. The entry below is written from the PR's description.

  - **Fixed: the pre-deliver lift fetches a private gitlab.com origin through glab's sign-in** (#2085, part of #2084). On a private GitLab origin the lift's `git fetch origin` had no credential (`could not read Password for https://***@gitlab.com`), so the lift was skipped and the core#431 re-verify on the remote tip never ran. A GitHub origin (core#1959) already had a credentialed retry after the plain fetch, and an Azure DevOps origin (crew#933) is fetched with the daemon's credential from the start; GitLab had neither. Now, after the plain fetch fails and the GitHub retry does not apply, an https origin that is a project on gitlab.com is fetched again from its canonical URL `https://gitlab.com/<project>.git` with crew's own mechanism: every inherited credential helper is reset and `!glab auth git-credential` is git's only helper for gitlab.com, so git asks glab and the engine never reads or holds the token. glab gets no forge token from the environment (`GITLAB_TOKEN`, `GITLAB_ACCESS_TOKEN`, `OAUTH_TOKEN`, `CI_JOB_TOKEN` and `GLAB_DEBUG_HTTP` are removed). The core#1959 hardening applies, and `http.followRedirects=false` is now set last, unscoped and for the exact fetch URL, on both retries. There is no retry when the repository's own config steers HTTP or remaps `remote.origin.fetch`, when a `url.*.insteadOf` in any scope rewrites the canonical URL, or when a remote is named the canonical URL; the shared check (`refuse_steered`) now also guards the GitHub retry. stderr is read on its own thread inside the deadline, so a credential helper's child that holds stderr cannot hold the fetch (on unix the group kill reaches git and its descendants; on Windows only git is killed). An explicit `:443` on an https origin is the same host. The plain fetch still goes first, and the same path serves the run-base fetch, so a private GitLab run also starts on the remote tip.
  - Known limits: only gitlab.com (a self-managed GitLab host declared in crew's `forgeHosts` is not read by the engine and still falls to the plain fetch and a disclosed skip); an ssh GitLab origin whose plain fetch fails is not retried; the advisory selftest S04 reads NEUTRAL on this change for a harness reason outside it (N14).

- **core-ts 0.18.6** — 2026-12-04 — patch release on main 88e13a44. It carries 1 PR since 0.18.5: #2081 (refs mikeparcewski/wicked-studio#1542). #2080 is the 0.18.5 lockfile re-stamp. This is a patch, not a minor: the change is inside the engine's power hand-off rows, and the binding's TypeScript surface (`index.d.ts`) does not change. The entry below is written from the PR's description.

  - **Fixed: the QE hand-off step reads skipped (not passed) after an operator skips QE at that gate** (#2081, refs mikeparcewski/wicked-studio#1542). After **Skip QE with a reason** (`skip_qe`), the run's QE decision became `skipped`, but `power_gate::handoff_step` still wrote the QE hand-off row `passed`, so studio's step rail read `QE · Codex · passed` beside `QE acceptance: skipped by operator` (t25 run 94f1587d). Now a `passed` QE row is written `skipped`, with the decision's first line (at most 300 characters) as its summary, when the QE decision is an operator skip made at a gate at or after that unit. A launch-time skip, a skip at a gate before the QE unit, a QE re-run after the skip (its own pass still reads `passed`) and every other step are unchanged. Studio needs no change: it already renders a `skipped` step.
  - Known limits: hand-off rows already stored (for example run 94f1587d's) are not rewritten; only new rows change.

- **core-ts 0.18.5** — 2026-12-04 — patch release on main a2b5b63a. It carries 1 PR since 0.18.4: #2078 (part of #2058). #2076 is the 0.18.4 lockfile re-stamp. This is a patch, not a minor: the change is inside the engine's rule check, and the binding's TypeScript surface (`index.d.ts`) does not change. The entry below is written from the PR's description.

  - **Fixed: the rule judge reads the whole change in one call, with its prompt on stdin** (#2058, #2078). A big change used to be judged in parts of about 60 KB, then on the files a rule named, at most twice, so the files one rule needed could miss each other: on t23's run 0f762901 (Test round 3) four rules came back unchecked on a 360 KB change. Now each batch of rules is judged in one call that holds the whole change; the parts and named-file calls are deleted, not kept as a fallback. `EVIDENCE_CAP` is 512 KiB (was 64 KiB): a change in review over it goes to no judge, and its rules are unchecked with a reason that gives the change's size and the cap. The judge prompt goes on stdin for claude, codex and pi (`pi -p` with no message argument), and, with fold C, for copilot and opencode (`opencode run` with no message argument; copilot without its prompt slot and the bare `-p`/`--prompt` before it). Model calls on copilot and opencode stay refused, by name, in `SeatBallots::run_ballot`. One live call on the round-3 prompt (366,704 bytes, real codex, stdin): 49.8 s, all five rules answered with cites. opencode reading a 366 KB piped prompt was seen on a real v2.0.25 call (coord, 12-01); copilot over stdin is from its docs only.
  - Known limits:
    - N12: a custom argv-only judge seat on a Linux host leaves a prompt over 128 KiB unchecked, naming the seat and the limit (W6; the operator ruled reach 1).
    - N13: agy as a judge by override takes the same path (W6).
    - N14: the wicked-ci selftest S04 (advisory) fails on #2078: its pinned opencode stand-in reads its prompt from argv only. The harness fix is booked after the freeze.
    - N15: a malformed copilot template with a duplicate `-p` keeps it after the rewrite (W1).
    - The rest are as #2078 lists them: council ballots stay at `PROMPT_BUDGET`; the Windows argv check counts the prompt, not the whole command line (W6); a host-launched opencode seat works in the daemon's working directory, and an opencode judge can run read-only shell calls (W4 each, held by the container floor).

- **core-ts 0.18.4** — 2026-12-01 — patch release on the train-24 cut 993490b1. It carries 1 PR since 0.18.3: #2073. #2074 is the 0.18.3 lockfile re-stamp. This is a patch, not a minor: the change is inside the engine's gate read and the binding's store read, and the binding's TypeScript surface (`index.d.ts`) does not change. The entry below is written from the PR's description.

  - **A gate read reuses the skills generation it verified, and reads its record on a pooled connection** (crew#1950, #2073). On a run parked at an escalation gate on a step that names a skill, `GET /runs/:id/gate` was slow under load. Its `actions` part re-loaded and re-verified the whole published skills generation (`WICKED_SKILLS_SNAPSHOT`) on every read, opening every `SKILL.md` and listing every directory; each open waits under endpoint load. Its `record` part opened the store file on every call. Now the gate read keeps one verified generation per process. It is keyed by the `WICKED_SKILLS_SNAPSHOT` path plus a stat (no open) of the generation root and its `snapshot.json` (dev and inode on unix, size, mtime; no mtime means it is never kept), and reused while both are unchanged. A load that fails is answered with its error and drops the entry. Only the advisory action list reads this way: the answer on the actor, a launch, distribution and spawn still resolve the skills ladder fresh, and the live plugin-cache rung is unchanged. The record read goes through the core's read model (`Core::interaction_requests`, a pooled read-only connection at the last committed state, no wait for the actor), and falls back to the old read-only open when there is no read model or the read fails. Measured side by side on two selftest daemons under a release cargo build (load 7.3-78.8): reads >= 2 s 26 -> 0, p95 3.664 -> 0.051 s, daemon slow-read lines 26 -> 0. The re-sample on the certification daemon is the t24 leg.
  - Limits:
    - A file below a generation's root that is edited in place while its index stays untouched is not detected by the gate read. crew never does that, and treats it as a modified snapshot (`verifyCurrent`). The decision path still verifies fresh.
    - Concurrent first reads after a publish each load the generation once. crew already shares one gate read per run.
    - `judge_unavailable` gates still re-read the run once through `rejudge_readiness` (W6, from core#2063).
    - R-B (coord, 12-01): one documentation fix only (the after window's median load is 14.7, not 14.4), folded in #2073's description; no code finding.

- **core-ts 0.18.3** — 2026-12-01 — patch release on the train-23 cut 35c2b495. It carries 3 PRs since 0.18.2: #2067, #2069 and #2071. #2066 is the 0.18.2 lockfile re-stamp. This is a patch, not a minor: all three change the engine's rule check (`src/rule_check.rs`), and the binding's TypeScript surface (`index.d.ts`) does not change. The entries below are written from the PRs' descriptions.

  - **A part holding only an oversized file still gets the named-files call** (core#2058, #2067). On a large change judged in parts, a rule the parts could not decide is now asked on the files the judges named, even when one part held only a file too big for any call (for example a 243 KB `package-lock.json`). That file is listed as not shown, and a KEPT must rule it out by name. Before, the call was never made, and the rule came back unchecked.
  - **The named files a full first call left out are shown next** (core#2058, MCPS-1007, #2069). A rule asked on the named files gets a second call. That call shows first the named files that fit. A named file bigger than `EVIDENCE_CAP` stays listed as not shown. When the named files do not fit in one call, the second call is not made, and the rule stays unchecked. The files the first call showed whole and its judge did not name are listed as read by that judge, and the call goes to the same seat. A rule that needs more than one call's worth of files, such as an SPDX header on every source file, can now be kept or broken instead of coming back unchecked. A BROKEN is never carried. A seat whose answers do not count carries nothing. A dead reader leaves the rule unchecked.
  - **A KEPT must rule out each file it was not shown** (core#2068, #2071). A KEPT on the named files no longer counts in two cases. In the first, it names a changed, not-shown file only to say that file was not reviewed: a fixed list of admission phrases is checked in the clause naming the file, and "not shown" is not on the list. In the second, the file is mentioned only inside another changed file's name. A changed file with a path shorter than 3 bytes (`go`) now counts as named when an UNKNOWN or a BROKEN claim names it whole. In a claim, a short path counts only beside a longer one.
  - Limits:
    - The admission check is a fixed phrase list. An admission in other words, or one made in a separate sentence, still counts as a rule-out (below W8).
    - Some false rejections fail closed by design. A file whose own name holds an admission phrase (`src/unreviewed.ts`) can never be ruled out. An admission phrase inside another changed name, in the same clause, refuses the KEPT. A changed file named `;` or `data.` joins two clauses.
    - An empty changed path panics in `rules_out`. Git's change collection drops empty entries, so no journey reaches it (W2).
    - A short prose word that equals a short changed path grows a doubt scope (fail closed, W4).
    - `rules_out` scans the KEPT's text once per changed path, for each not-shown file; memory is O(text) per path.
    - The oversized-file exception keys on size, not file type. A read file is trusted to the seat that read it, whose UNKNOWN named none of those files. A rename shown under one path does not mark its other path as shown (pre-existing).
    - A lockfile part that answers UNKNOWN without naming any other file still gives no scope.

- **core-ts 0.18.2** — 2026-11-30 — patch release on the train-23 cut d1ec77a1, carrying 1 PR since 0.18.1: #2063 (#2064 is
  the 0.18.1 lockfile re-stamp). Patch, not minor: the change is inside the engine's gate read, and the binding's
  TypeScript surface (`index.d.ts`) does not change. The entry below was written from the PR's description.

  - **A gate read reads the run and the skills once** (crew#1950, #2063). One `gateActions` read probes every candidate
    answer through the decision path's pre-checks, and each probe re-read the run's records, its session and the whole
    skills tree; on a run parked at an escalation gate that took seconds under endpoint load. `refuse_before_resolving`,
    `floor_fix_route_for`, `rules_recheck_request` and `rejudge_request` now take the session and units their caller
    already read, and `skills_snapshot::routing_resolved_once` resolves the skills ladder once per read (a thread-local
    scope; nothing is cached past the read, nested scopes share the outer one, and the scope closes on unwind). On a copy
    of a real escalation gate's records (debug build, with stand-in references and output records) one read went from 70
    scans of the run, 26 session reads and 6 skills walks (917 ms) to 3, 1 and 1 (66 ms). The action list is unchanged.
    Limit: on a `judge_unavailable` gate with an eligible judge, `rejudge_basis` still re-reads the run once (one fixed
    extra read, W6).

- **core-ts 0.18.1** — 2026-11-30 — patch release on the train-22 cut fd3a714f, carrying 1 PR since 0.18.0: #2059 (#2060, the
  AGENTS.md instruction file, is docs only). Patch, not minor: the fix is inside the engine's rule check, and the binding's
  TypeScript surface does not change. The entry below was written from the PR's description.

  - **The rule judge is shown the changed files it names** (core#2058, #2059). When a change is judged in parts, a rule no
    part could decide gets one more call on the changed files the part judges named for it. That call now (1) adds the
    part's own files when a judge named only files elsewhere, (2) asks once more, at most 2 calls on named files per
    undecided rule, when the judge names changed files it was not shown, and (3) shows the named files' diff sections
    whole while they fit (packed in three tiers, smallest first within each: the files the last call showed, the files a
    judge named, then the files that share a part with an undecided answer; the chosen sections keep the diff's order); a file that does not fit is listed as CHANGED, NOT SHOWN, and a KEPT must name
    it and say why the rule does not bear on it. Only paths in git's own changed list count, matched whole, so a name the
    judge writes never reaches the filesystem. Limits: a rule that needs a file the run did not change still comes back
    unchecked, naming the file (W6); a rule still naming more files after 2 scoped calls stays unchecked; a file too big
    for any call alone is listed and never shown.

- **core-ts 0.18.0** — 2026-11-29 — minor release on the train-20 cut 270fe481, carrying 6 PRs since 0.17.0: #2048, #2046, #2049, #2052, #2050, #2054.
  Minor, not patch: `runEvents` can now reject and its history can hold `eventLogGap` entries (#2052),
  `unitReassigned` gains `supersededAttempt` and a new `supersededWorkerExited` frame (#2054), and
  `WICKED_CODEX_WORKTREE_OK` is retired (#2050). The entries below were written from each PR's description.

  - **A run log read is complete or says where it is not** (core#2051, #2052). `runEvents` either resolves with the run's
    history as of the call, where each hole the log marks is an `eventLogGap` entry (`{type, session, reason, dropped,
    seq, ts}`), or rejects when the engine cannot vouch for the history (the read barrier was not reached, the log exists
    and cannot be read, or records were lost that the log does not mark yet). A rejection means "cannot tell", never
    "nothing happened". Every `seq` a reader sees is durable. Limit: losses still pending when the process exits go with
    it, so a crash between a lost record and the run's next good write leaves that hole unmarked (no reader was shown it;
    the next life's first record carries `daemonRestarted: true`).
  - **A superseded worker's exit is a frame** (core#2053, #2054). A reassign of a running unit marks the attempt it
    replaced (`unitReassigned.supersededAttempt`, `null` when no worker was out). When that worker's result arrives, the
    engine emits `supersededWorkerExited {session, ord, attempt}` once: from then on nothing that worker ran writes to
    the worktree, except what its reap does not reach: a descendant that left the seat's process group (`setsid`), a
    grandchild on a Windows host, a process the kernel could not end within the reap's bound, and the PTY session
    carrier's terminal. The frame is never emitted for a worker that does not return, nor for one superseded before a
    daemon restart, so a missing frame means "not known gone".
  - **The unit timeout is read when each turn starts** (crew#2013, #2050). A saved `WICKED_UNIT_TIMEOUT_SECS` applies from
    the next turn without a restart; one turn reads it once, so it never gets two limits.
  - **`WICKED_CODEX_WORKTREE_OK` is retired** (crew#2013, #2050). Every codex seat follows the bench rule on bound
    host-floor runs; the container floor keeps codex as before.
  - **A power launch keeps the workflow's unconditional human stop and the steps it reads** (core#2045, #2046). Under the
    default Power setting, a step whose gate is `human_confirm{unconditional:true}` or higher is never dropped at launch,
    so a learn job runs scope, research, synthesize and walkthrough (and stops there) before author and review.
  - **A monitor after a send-back never takes the judge's slot** (core#2044, #2048). In a stand-in run, the judge's verdict
    counts on the first pass after a send-back; the person no longer has to press "Re-check the rules" at each later
    rule-checked step.
  - **The partial-clone warning shows on every read a person sees** (core#2047, #2049). The repo list and the three repo
    setters carry the `partial_clone_gap` warning while the gap is there; a `git fetch --refetch` that fills the objects
    drops it within 10 s. The check runs off the actor, on the binding's pool.

- **core-ts 0.17.0** — 2026-11-28 — minor release on the train-19 cut aa0f9746, carrying 10 PRs since 0.16.2: #2021, #2025, #2027, #2023, #2031, #2032, #2033, #2038, #2037, #2040.
  Minor, not patch: #2023 and #2037 add per-repo seat settings to the binding. The entries below were written from each
  PR's changelog entry (from the PR description where it had none).

  - **A repo can name its own seat base image** (core#1043 part 3, #2023). `setRepoSeatBaseImage` stores a local image
    reference on the repo, and its units' seat images are built on it instead of the daemon's base. It wins over
    `WICKED_SEAT_BASE_IMAGE` and works like it: never pulled, keyed by its image id, no toolchain layer added, and a base
    the runtime lacks is refused.
  - **A repo can set its own seat memory limit** (#2024, #2037). `setRepoSeatMemory` takes a whole number with k/m/g, at
    least `1g`, and overrides `WICKED_SEAT_MEMORY` for that repository's seats. `wicked-core seat-image build --repo <id>`
    prebuilds the seat images a registered repository's units use.
  - **A send-back at the terminal gate reviews the last unit** (#2005, #2021). A send-back at the gate after a run's final
    step (the demo review's Record it again) goes back to the last creator step with the note, instead of being refused.
  - **A crash during a send-back no longer strands a run at an answered gate** (#2022, #2027). Request changes, and
    accepting an evaluator's suggestion, commit the answer together with the rewind of the run's steps. If a rewind
    write fails, the rows are put back before the error commits; if putting them back also fails, the error names both
    and the run can still be left at an answered gate (a known limit).
  - **A failed "accept the suggestion" takes the edit back out of the worktree** (#2029, #2033); **accepting a suggestion
    is refused over hand edits**, naming the changed paths, and the gate stays open (#2036, #2038).
  - core-ts: the platform lockfile entries are re-stamped for the published 0.16.2 (#2025).
  - Tests: the gateway log tests install their kubectl stubs out of process (#2028, #2031); the #1993 test reads its killed
    child gone once (#2030, #2032); the event-log tests wait for the run's terminal event in the log (#2035, #2040).

- **core-ts 0.16.2** — 2026-11-27 — patch release on the train-18 cut 4d735293, carrying 6 PRs since 0.16.1: #2012, #2013, #2014, #2016, #2006, #2018.
  The entries below were written from each PR's changelog entry (from the PR description where it had none).

  - **A member-step council the final pass outlived keeps its voters** (core#2011, #2012). When the runner's final-pass
    wait outlived a member-step council that had convened, the step review had no dispute and the delivery dropped its
    voters (and any stand-in that sat). That step review now gets a timeout no-verdict dispute naming the seats that sat
    and their independence.
  - **A gh that leaves a child behind no longer loses the credential** (core#1993, #2013). On unix, when a child gh left
    keeps stdout open, the engine's `gh auth token` read ends gh's process group at the deadline. It then keeps the
    token gh printed instead of failing with "did not answer".
  - **A stand-in reservation nobody received is failed, not seated** (core#2009, #2014). When the asker stopped waiting
    before the reply arrived, its bindings stayed `seated` with nothing run on them. They are now marked `failed` on the
    run's record; their keys stay taken, so no key is minted twice.
  - **A review's ITEM verdicts survive the findings cap** (core#2004, #2006). Past the 4096-character findings cap, every
    `ITEM` verdict and the verdict line stay whole in the gate's verdict summary. Steering-rule `N/A` lines are cut
    first, and a note says how many lines were cut.
  - **A team stand-in reservation its asker lets go is abandoned, not seated** (core#2015, #2018). A reply that landed
    just after the wait timed out, or stand-ins a council dropped at its budget check, left bindings `seated` with
    nothing run on them. One `AbandonStandIns` command now marks each one `failed` and `abandoned`.
  - CI: the selftest pins wicked-ci main aea26cb9, so U04/U06 answer the stand-in choice (wicked-ci#97, #2016).

- **core-ts 0.16.1** — 2026-11-27 — patch release on the train-17 cut 10788226, carrying 7 PRs since 0.16.0: #1986, #1989, #1990, #2002, #2008, #2010, #2007.
  The entries below were written from each PR's changelog entry (the PR title where it had none).

  - **domain:** the coverage report and the 1.2.0 domain model agree on old-loop rules. In a store that holds a 1.2.0 build or any J6 v3 row, a rule the retired page loop wrote is no longer counted, because the model skips it. A store the old loop alone wrote keeps its 1.1.0 label. `domain-run` refuses a wicked-garden too old to map a domain, in words, before it runs anything. A domain build that another build overtook is still refused and writes nothing, and a test now pins this. (#1955, #1986)
  - **A big change's rule check asks its parts at once** (core#1958, #1989). A change too big for one judge call is
    judged in parts; the parts after the first now go to the same judge seat together (at most 3 judge calls in
    flight for the whole check), not one after another, and are read in part order as before. A `/new mcp`
    review step's rule check took 21 minutes, most of it parts and re-asks waiting in line.
  - **The engine reads a private GitHub origin with the deliver credential** (core#1959, #1989). On a repo whose
    `git fetch origin` is refused (no git credential helper), the run base and the deliver lift fetch once more
    with the credential the deliver step uses (`GH_TOKEN`, else gh's login for github.com), so a run no longer
    starts on a stale base while its record says it is current. A repository whose own git config sets `http.*`
    settings, or maps `remote.origin.fetch` other than git's default, is not given the credential, and the
    run's note says so.
  - **standin:** seat stand-ins for team councils, monitors and one-seat publishes (#1972, #1973, #1974, #1985, #1926; #1990).
  - **standin:** team stand-ins as role records; an abandoned reservation reserves nothing (#1997, #1999; #2008).
  - **A partial clone missing recent history is caught before the run** (core#2001, #2010). On the container floor, a run
    whose base is a partial clone missing objects of its last 50 commits is refused at its start, with the remedy,
    instead of at its first step. Registering such a checkout warns on the repo card.
  - **domain model**: a requirement is now a statement that a shown sentence of a business rule group cites (wicked-garden#1545, #2007). Statements cited only by housekeeping groups or withheld sentences, and open statements, move to the new optional `metadata.statements` (schema bundle 1.4.1). A code edit keeps its requirement, shown stale. Needs wicked-crew with wicked-crew#1961.
  - **test:** the judge-registry seat-directory check runs alone in a child process (core#2000, #2002).

- **core-ts 0.16.0** — 2026-11-26 — minor release on the train-16 cut f413ba88, carrying 12 PRs since 0.15.51: #1968, #1966, #1967, #1963, #1978, #1976, #1984, #1983, #1969, #1951, #1982, #1987. The engine's domain CLI loses commands and flags (J6 C3, core#1951, below), so this is a minor version. It builds on wicked-estate 0.36.2 (estate#642: `memory.learn` honours its scope and tier).
  The entries below were written from each PR's changelog entry (the PR title or body where it had none).

  - **The requirements minimum is gone from the engine** (core#1924, J6 C3; phase 2 after crew#1930 and studio#1434).
    A 1.2.0 domain model has no minimum, and the last configured minimum went with the 1.1.0 build. Removed, each
    refused by name before anything is opened (a flag in either spelling, `--name value` or `--name=value`, exit 1;
    a removed command, exit 2 with usage, before the engine starts):
    - `wicked-core domain-graph --schema-version 1.1.0` (the 1.1.0 build from confidence annotations), with its
      `--coverage <F>` and `--min-coverage-pct <N>`; `domain-graph` builds 1.2.0 only (`--schema-version 1.2.0`
      is still accepted; with no value or given twice it is refused), and `--retire` is checked the same way.
      Stored 1.1.0 graphs are still read.
    - `wicked-core coverage --min-coverage-pct [N]` (its exit 3); `coverage` only reports.
    - `wicked-core requirements-target` (the repository's own target; a stored target node stays inert) and
      `wicked-core seed-domain-validators` (the coverage validator, its script, its criterion and its pin
      `COVERAGE_VALIDATOR_PIN`, and the preset's plan-time seed). A stored workflow that still pins that validator
      (`9a2c71609c3e3ced`) is refused by name at plan time.
    - `WICKED_REQUIREMENTS_MIN_COVERAGE_PCT` and, in `wicked-governance`, `MIN_COVERAGE_ENV`,
      `DEFAULT_MIN_COVERAGE_PCT`, `parse_min_coverage_pct`, `min_coverage_pct_from_env`, `repo_min_coverage_pct`,
      `set_repo_min_coverage_pct` and `effective_min_coverage_pct`.
    - `scripts/install-local.py` checks the installed binary's version only (it asked the binary for that pin).
    The requirements read of a stored 1.1.0 graph labels it with the minimum its own build recorded, or none
    (`ModelCoverage.min_pct` is optional in Rust; a label written into a graph always carries it, as the schema
    requires), and its `target` is always null.

  - **A stand-in seat is named as one in the team's words** (core#1952). When a step's creator was a stand-in
    (`claude~1`) and no other seat could watch it, the absent reviewer's error read "the roster has no seat distinct
    from the PA (claude~1)", and studio shows that text as written. It now names the stand-in by its CLI and says
    so: "(Claude Code, a stand-in)". The council positions and evidence the supervisor writes name seats the same
    way; a real seat keeps its key, and the parties keep the keys.

  - **The independence preflight answers only for roles the run's plan seats** (core#1954). A launch with no plan
    and no workflow plans one unit with no review step: the preflight no longer lists a reviewer, and its judge is
    conditional (the unit convenes one only when it changes the worktree). A team run's monitor row is sized from
    the plan's launch score and its own ask, not always three: a plan the PA scopes keeps the top band until its
    scope step scores it, and a zero target drops the row. `canStandIn` is true only where a stand-in sits today
    (the reviewer, the judge, the QE reviewer, a party's place, and the rule judge on a run that is not reduced);
    the council, rule council and monitor rows offer none.

  - **Retrying a step whose checks the disk stopped re-runs only the checks** (core#1962). The gate of a floor the
    machine stopped (no check ran for want of disk) says approving re-runs the checks, but the approve re-ran the
    step's seat. A creator with nothing left to change then failed the substance floor ("changed nothing") and
    spent a power round. A plain approve now re-runs the same checks on the work already there (`retry`, a new
    `FloorRerunMode`: an engine older than this one cannot read a unit that holds it, so do not roll back across a
    run with one); an approve with a note still runs the step again. A power build's disk refusal spends no
    hand-off round either, and a checks-only re-run leaves queued operator messages for the next seat that runs.

  - **A message to a step in the middle of its turn is refused instead of silently dropped** (core#1964). On a run with
    no live terminal, a message to the seat of the step running now was queued for that step. A step takes its
    messages when it is dispatched and, unless it is a power build between turns, reads none while its turn runs, so
    the message never arrived while the inject answered OK. Such a message, a broadcast included (core#1486 keeps a
    step's messages from every other step), is now refused with the reason (crew's route answers 409), and so is one
    to a step a gate retry is running again. A step not yet dispatched, and a power build between its turns, still
    hear theirs.

  - **An app's worktree may name its own files by absolute path, and `cd` inside itself, again** (core#1956). The
    estate fence's raw-SQLite arm still refused two spellings from an app's worktree under `WICKED_HOME/apps`:
    an absolute path to a file of the worktree (`python3 <worktree>/check.py`), and a `cd` inside the worktree
    followed by a `..` word (`cd queries && python3 -c 'open("../apps.json")'`), which was judged from every
    directory the line could reach, the worktree root included. An absolute occurrence of the home that spells
    exactly one file of the tree (the tree, then plain path characters with no `..`, as the whole word or as a
    quoted literal in an interpreter's inline program; no link out of the tree or into another store) is now the
    tree's business, and a line
    `cd <plain dir> && …` whose later words cannot move the shell or the program is judged from where that `cd`
    leads. Every other spelling and line is judged as before, and every existing deny still denies. Known limit:
    a `CDPATH` the seat's shell inherits can send a bare `cd <dir>` elsewhere.

  - **Each npm package of a seat's tree gets its own `node_modules`** (core#1970). On pod seats the engine filled one
    read-only `node_modules` claim, from the root's lockfile. A run that built a new package in a subfolder
    (`notes/`, with its own `package.json` and lockfile) left its seats resolving the root's dependencies, so QE's
    harness crashed on a version the subfolder had not locked, while the floor, which installs per package, passed.
    The seats now get a claim for the root and for each subfolder package with its own npm lockfile (not pnpm or
    yarn) that the root's workspaces do not hold. A package inside another such package is left to that package's
    install, a dir spelled with a glob or quote character is left out, and past 8 packages the rest are named on
    the stream. Each claim is filled as the floor fills that package and mounted read-only at its own
    `node_modules`. A package's own `.gitignore` counts for its `node_modules`. The set is read again at every unit,
    so a package a step adds is filled before the next seat. A tree whose only npm package is in a subfolder is no
    longer "not node". A package whose install fails makes the result a failure, and the claims that did fill are
    still mounted. A tree with no subfolder npm lockfile ends at its root before any snapshot, as before. Host
    (non-pod) seats still install the root only.

  - **An unanswered process rule is not asked again alone** (core#1958). A one-line README change's rule check
    took 704 s. The first round's process call left a process rule (RVWL-*) unanswered, and the check launched a
    second seat run for that rule alone, before the gate could open. A process rule's row never blocks,
    so the review check no longer asks it again: it stays `unchecked` and its reason says it was not asked again.
    Change rules are still asked again alone, as before.

  - **A rule judge lost at run time falls back to the judge stand-in** (core#1949). On a consented stand-in-aware
    run, the steering-rule check took the run's judge stand-in only when no real seat was admitted. A real seat
    that failed as a seat, or whose KEPT was refused for calling the work's provider, left its rules unchecked.
    The stand-in now judges those rules once every real seat of the check is lost. It is never part of the
    rotation or the council pool, and a BROKEN a real seat reached stands. A seat record keyed like the stand-in
    (only an operator's `clis.toml` can name one) no longer answers as it, nor gets its provider waiver.

  - **A broadcast sent while its step is mid-turn is held for the next step** (core#1979, the core half of
    crew#1942). Since core#1964, a broadcast to a step that is already working on this attempt (no live terminal)
    was refused. crew's working-document "Next" notes are such broadcasts, so a note written while a step ran
    never reached the run. The engine now holds the broadcast for the next step that reads operator messages (a
    seat step; a tool step reads none), which takes it at dispatch with its other operator messages. It is that
    step's alone: the running step, even when a gate retry runs it again, does not take it. With no such later step
    it is still refused, with that reason. A message for the running step's own seat is still refused. A message
    still queued when a run ends goes with it, so a relaunch that reuses the run's id never hears it.

  - **The self-test pins wicked-ci 3ca93005** (wicked-ci#91): the advisory S04 no longer fails a valid stand-in choice whose only unfillable rows are conditional.

- **core-ts 0.15.51** — 2026-11-26 — patch release on the train-15 cut 14212d70, carrying 10 PRs since 0.15.50: #1939, #1942, #1943, #1915, #1922, #1941, #1947, #1948, #1960, #1950.
  The entries below were written from each PR's changelog entry (the PR title or body where it had none).

  - **A stand-in run keeps every judge stand-in on its record** (core#1953). Each fold records its answered judge's
    binding on the stored session. The actor then wrote back its own copy, read before the fold, which dropped the
    binding and the stand-in label. The next gate re-minted the same slot, and the run's `standIns` under-reported
    who stood in. The post-fold write now keeps the fold's bindings, in reservation order, and its label, the same
    way it keeps the fold's benches and floor overrides.
  - **An app's worktree under `WICKED_HOME` is no longer read as the graph store** (crew#1935). crew keeps app
    repositories and their worktrees under `WICKED_HOME/apps`, and `WICKED_HOME` is one of the store locations the
    estate-command fence's raw-SQLite arm guards. Every relative path-shaped word of an interpreter's program text
    (`.`, `f.name`) resolved from the worktree into `WICKED_HOME`, so crew's own taught apps self-check
    (`python3 -c '...' | wicked-garden run scripts/mcp/shim.py call mcp:apps/check --args-file -`) was refused as
    a raw SQLite open of the graph and no Apps build landed. For a store location that holds the unit's own
    worktree, a relative word now names the store only when it resolves inside that location and outside the
    worktree (same normalize and symlink chain as the boundary). Still refused: the pin variables, every absolute
    spelling (the literal arm is unchanged here; core#1956 later lets a file of the worktree through), `../../memory.db`, `cd <home> && sqlite3 memory.db`, and an existing
    link in the tree to a store.

  - **Floor exclusion is on by default** (core#1101 item 3, operator decision 2026-11-25). `WICKED_FLOOR_EXCLUDE`
    unset, `on` or `1` now enables pre-existing-failure exclusion: a head red only on tests its red base also
    fails passes with "N pre-existing excluded: …", when the base's build guide is usable and verified by every
    required probe. `off` or `0` turns it off (and so does any other value, as before): a red base then escalates
    as `base_red_unseparated`. The four exclusion-only fixes the switch waited for shipped in #1766.

  - **The stand-in gate's hold reads as a person's sentence** (core#1930 F7). On a stand-in-aware run with no
    consent, a judge or a QE reviewer that no helper could be holds the run at `stand_in_needed`, and the gate
    prompt shows the hold's reason as written. That reason began "the run requires QE acceptance (qe_acceptance)
    and no helper …" (and "the run requires a judge (judge) …"): a lowercase sentence start and an engine token.
    It now reads "The job needs a QE review of its evidence, and no helper that did not build the work can do it:
    …" and "The job needs a judge, and no helper that did not build the work can be it: …". A QE hold an engine
    already wrote in the old words stays the QE layer's (a run waiting at its gate across an upgrade).
  - **A review judge reads the lines a finding cites, and an unclosed verdict gets one confirm** (core#1945). A
    judge call had no tree: its evidence carried only `git status` and `git log --stat`, so a finding that cited
    `src/math.js:6` handed the judge nothing to read, and a reply that opened a verdict and never closed it was
    denied for good (run f1d5b8e9 could not finish its review step). The judge's evidence now carries each
    `path:line` the work cites, read beneath the worktree root (relative paths only, no links, redacted, at most 12
    cites and 6 KiB). A well-formed `PASS` with no closing line gets one confirm call to the same seat: `PASS`
    closes it, anything else fails closed; an unclosed `REJECT` stays a REJECT.
  - **The rule check takes the run's judge stand-in when no real seat is left** (core#1944). On a run whose person
    agreed to stand-ins, the review step's steering-rule check used to find "no signed-in judge seat distinct from
    the work's creators" and leave every rule unchecked. It now uses the same judge stand-in the actor offers the
    unit (one binding, never counted as a second helper), runs it on its base's record with the stand-in preface,
    and names the binding key on its rows. It fills only a shortage of distinct seats; councils still draw real
    seats only.
  - **J6 v3 core: the two-step `domain-extraction` preset with its scope, and domain model 1.2.0 with rulings**
    (C1b + C2). The preset becomes two host steps (`domain-run` runs garden's `scripts/domain/run.py` with the run's
    scope; `domain-graph` builds the model), and the old extract loop is deleted. `LaunchSpec.scope` is checked at
    launch: a `domain-extraction` launch without one, a scope on another workflow, and a malformed scope are refused.
    The builder writes the 1.2.0 model from garden's v3 rows, and `Core.domainRuling` records a person's Confirm or
    Reject and rebuilds it. (#1922)
  - Maintenance: the platform lockfile entries re-stamped for the published 0.15.50 (#1943); CI re-pins the selftest
    to wicked-ci main (#1942); core's readers tested on a store written by estate's codegraph (#1939).

- **core-ts 0.15.50** — 2026-11-25 — patch release on the train-14 cut 0059bfc3, carrying 22 PRs since 0.15.49: #1890, #1895, #1899, #1898, #1900, #1896, #1897, #1901, #1894, #1908, #1911, #1910, #1917, #1918, #1923, #1907, #1914, #1929, #1931, #1932, #1934, #1935.
  The entries below were written from each PR's changelog entry (the PR title where it had none).

  - **Reading a repo no longer rescans its checkout** (core#1933, the core#1932 follow-up). Since core#1932
    every `get_repo` and `list_repos` detected the repo's seat layers on the checkout inside the actor, listing
    up to 257 directories: several times per dispatched unit, and once per repo on each studio poll. Now only
    the reads a person sees derive `RepoEntry.seat_layers` (`Core::list_repos`, and the replies of
    `register_repo` and `set_repo_seat_layers_off`). The engine's own reads carry no rows and list no
    directory, and none serves the copy stored in the record. The list's detection is reused for 10 seconds
    per checkout, so a marker added or removed shows within 10 seconds.

  - **A repo shows the toolchain layers its seats get, and a person can turn one off** (core#1043 part 2,
    core seam). `RepoEntry.seat_layers` is derived from the registered checkout on the reads a person sees
    (core#1933): one row
    `{id, enabled, off_by}` per detected layer, where `off_by` is `repo`, `daemon` (`WICKED_SEAT_LAYERS=off`)
    or `operator_base` (`WICKED_SEAT_BASE_IMAGE`). `Core::set_repo_seat_layers_off(repo, ids)` (binding
    `setRepoSeatLayersOff`) persists `RepoEntry.seat_layers_off`. Ids are checked against the layer catalog,
    re-registration keeps them, and `[]` clears them. Dispatch hands the list to each unit on
    `GovernanceContext.seat_layers_off`, and the container arm leaves those layers out of the seat image. All
    fields are additive.

  - **A person's edit at a mid-run plan gate reaches the plan and the units that run** (core#1925). An edit that
    restates a held step now amends it, field by field: what the person sets replaces the held value, and what they
    leave out keeps it. Before, the edit added nothing for a restated step id, so the accepted rev was the held plan
    unchanged, or the edit was refused as "the proposal adds no step". The edit is refused by name when it changes a
    step that was ever dispatched, moves a step to another catalog entry, clears or swaps a validator pin, drops a
    deliverable or an input a step read, or changes a check-bearing step beyond its instructions. The refusal names
    the changes in the words studio shows (worker pool, validator, time budget) and says what the person can do
    instead. Additive `WorkUnit.plan_rev`: the accepted plan revision a unit was last dispatched under (absent until
    dispatch, kept through a rewind).

  - Retire a requirement whose code was deleted (#1698) (#1890)

  - Say skipped CLIs' shared reason once (garden#1543) (#1895)

  - Pytest/ruff/mypy caches are no left outputs, so test and lint are reused (core#1870) (#1899)

  - A redirect target ends at a glued control operator (core#1852) (#1898)

  - The latest same-change row decides before judge exclusions (core#1855) (#1900)

  - Hand a ballot's prompt on stdin, byte-exact at any size, on both floors (DES-j6-build C0a) (#1896)

  - A checkout whose parent folder cannot be written still starts runs (core#1860) (#1897)

  - Never remove a seat image pin a starting launch still holds (core#1848) (#1901)

  - A shipped Tool step makes model calls through the daemon's own seats (DES-j6-build C0) (#1894)

  - Pass the refuse closure by value (clippy needless_borrows_for_generic_args) (#1908)

  - Pin a container claude out of server-managed settings (core#1823) (#1911)

  - Optional read roots; one over the copy-in cap is left out with a note (core#1463 item 1) (#1910)

  - A run's own seats, the step's end cancels its calls, named overflow, startup sweep (J6 C1a) (#1917)

  - Estate 0.35.11, so read-only estate 0.35.11 readers open the engine's stores (estate#601) (#1918)

  - Follow-ups to core#1463 R2 (one path resolution, note wording, test docs) and the team_gate floor race (core#1916) (#1923)

  - Compose a repository's toolchain layers into its seat image (core#1043, core half) (#1907)

  - A stand-in QE reviewer for a one-CLI run; host-floor stand-ins start fresh (core#1847, #1881; part of #1843) (#1914)

  - Core on the wicked-estate 0.36.0 crates (estate#601, train 14) (#1935)

- **core-ts 0.15.49** — 2026-11-24 — patch release on the train-13 cut 919f3575, carrying 74 PRs since 0.15.48: #1734, #1735, #1739, #1736, #1755, #1756, #1754, #1751, #1752, #1760, #1763, #1770, #1777, #1764, #1759, #1765, #1771, #1766, #1774, #1768, #1782, #1783, #1784, #1788, #1787, #1790, #1793, #1778, #1798, #1797, #1800, #1796, #1802, #1804, #1806, #1807, #1809, #1811, #1812, #1813, #1815, #1816, #1818, #1819, #1820, #1824, #1825, #1826, #1827, #1829, #1830, #1831, #1834. #1828 was reverted by #1833 before this release, so neither is listed, #1839, #1840, #1841, #1844, #1850, #1851, #1849, #1865, #1856, #1866, #1867, #1871, #1872, #1874, #1878, #1880, #1879, #1883, #1885, #1854, #1891.
  The entries below were written from each PR's changelog entry (the PR title where it had none).

  - Pager allow-list, seat native build note and refusal memory, best-effort browser layer (core#1882, #1886, #1887, #1888) (#1891)

  - One seat-key parser and the reserved stand-in separator (DES-STANDIN-001 C1) (#1841)

  - One preflight says which independent roles a launch is short of (DES-STANDIN-001 C2, core#1721) (#1844)

  - Reuse the review's POL-2101 verdict on the same change; a seat-refused write holds the creator's gate (#1850)

  - Mint run worktrees beside the checkout, not inside it (#1851)

  - A cd into a chat's read-root repository is a read unless it writes (crew#1795) (#1849)

  - An empty scope on the shipped domain mapping scores no code touched (core#1838); bounded council slot probe (core#1794) (#1865)

  - A floor whose checks did not run for low disk asks for space and a retry (core#1846) (#1856)

  - A hand-off round's floor runs only what the round changed; a check that left outputs is never reused (core#1208, core#1157) (#1866)

  - The hand-off re-score reads QE's diff, an overridden floor is labelled, and an override of the targeted tests carries to the full suite (core#1709) (#1867)

  - A chat's follow-up turn keeps every unchanged read-only root; arm timing says why a root was re-read (core#1747) (#1871)

  - A missing host CLI's sign-in refusal ends with its npm install command (core#1845) (#1872)

  - A git read is an allow-listed form; everything else writes (core#1857, #1858, #1859, #1868) (#1874)

  - Every engine git runs without the Azure DevOps token and with fsmonitor off (wicked-crew#1843) (#1878)

  - A seat's declared native addon is built before it starts (core#1406) (#1880)

  - Headless Chromium and ffmpeg in every seat image (core#1455, core#1614) (#1879)

  - The idle-timer test installs its kubectl stand-ins without a writable fd (core#1769) (#1883)

  - On macOS a stopped command's group is signalled until no member is left (core#1835) (#1885)

  - Stand-in review in the engine, opt-in per launch (DES-STANDIN-001 C3a) (#1854)

  - The reviewer is asked for POL-2101's record line; a skip names only the held rules (#1839)

  - A council that never convened reads not_convened, not timeout (#1840)

  - A claude seat's tool children get a signed-in record for the unit's life (wicked-garden#1365) (#1834)

  - A cited path stands delimited; a paged dispute reaches a council (#1803, #1789) (#1825)

  - Keep the councils' share of the final pass (#1822) (#1826)

  - A required judge that was not due is on the receipt; a timed-out PA review keeps the member's output (core#1799, core#1801) (#1827)

  - A gate answer names the opening it answers (#1808) (#1829)

  - A host shutdown kills the install-time harness; facts dirs made private on upgrade (#1708, #1805) (#1830)

  - A validator's backgrounded descendants end with its verdict (#1810) (#1831)

  - Gate answers off the actor, a connection per read, one-run unit reads by name (core#1795) (#1806)

  - Stop a handed-off validator when its attempt is superseded (core#1742) (#1807)

  - Plan events carry each step's controls; the gate says what put the plan in its band (core#1259, core#1382) (#1809)

  - Content-filter refusal stem; a stdout refusal stays last behind a chatty stderr (core#1718, core#1720) (#1811)

  - Wait on the event, not a wall-clock margin, in the power voice and dispute deadline tests (core#1794) (#1812)

  - Delete the ACP session registry and other ACP-only code (#1813)

  - An exclusion needs the base's and the head's lists to cover their own runs (core#1767) (#1815)

  - Retire the base target claim without waiting under the leaf lock (core#1714) (#1816)

  - Bench a hook-silenced claude on the host floor; name each unit's scratch (core#1744, core#1758) (#1818)

  - Prove gateway record follower catch-up at release, else report incomplete (core#1716) (#1819)

  - An abandon verb ends one open sign-in (#1673) (#1820)

  - A one-run interaction read uses the name index, never a scan of every request (core#1795) (#1824)

  - Run the real-browser draft-render jail test on ubuntu and macOS (#1770)

  - `repo_checks.rs` net-negative by a verbatim move into child modules (#1768)

  - Re-stamp the platform lockfile entries for the published 0.15.48 (#1778)

  - Wait out a fork-held duplicate of the council slot before calling it leaked (core#1794) (#1800)

  - Resumed creator floors publish guarded journal checks; base runs kept per failing set; pre-floor wait named (#1152, #1217) (#1734)

  - A cancel never waits on the actor; its worktree cleanup stays on the record (#1409, #1434, #1435) (#1735)

  - The fold's pinned validator and creator diff, and the dispatch's project-graph vouch, run off the actor (#1739)

  - A relaunch never waits on the actor for a node tree's earlier reap (#1736)

  - Interactive-chat measures its revision (#1755)

  - The record keeps the case set it judged (#1756)

  - Run the counter directly, read-allowlist the render jail, record tool identity (#1336, #1337, #1335) (#1754)

  - A unit's stored output no longer carries the host temp path of a note the seat linked; the link is kept as `wicked-core-notes/<run>/unit-<n>/<file>` (#1380). (#1751)

  - A governed run on wicked-core can build `crates/wicked-core-ts` in its worktree: the root manifest excludes `wicked-worktrees` (#1109). (#1752)

  - Worktree owner markers are found through the admin dir git pairs with the tree from both ends, read without following links or blocking, and stamped (off the actor) on every re-entry of a persisted tree; a fresh mint that loses its daemon claim refuses (#1436). (#1760)

  - Base detection reads the held package dir; base provisions the root's native build for a member (#1110, #1408) (#1763)

  - Drop a run's blocks when it ends and at shutdown; a first block reaches a launch in preparation (#1777)

  - Strict snapshot for the introduced-dir read: force-added paths kept, unreadable subtree refused (#1764)

  - On boot, the daemon repairs the git links of its own run worktrees after their checkout moved, so a container seat can use a pre-move tree without a manual `git worktree repair` (#1662). (#1759)

  - Odd export paths keep their own attributes; in-memory core dates deliverables; memory URIs get no log root (#1765)

  - Team councils exclude parties by identity and take the host council slot (#1771)

  - Exclusion-guide probes — complete list, bound qualifiers, unique pass, first-alone multi (part of #1101) (#1766)

  - Reap carried ballots before the host slot is released; read seat stdout byte-bounded (#1774)

  - A container seat never mounts its code graph, so a project graph over 512 MiB no longer refuses every seat (#1782)

  - One-port jails for the walkthrough and Linux demo recorders; captioned demo copy (#1783)

  - Refuse a missing seat base before the build, ship the nopush helper, re-arm a jail whose mask dir vanished (#1784)

  - **Container seats, codex:** a codex container (k8s) seat signed in with ChatGPT now recovers from an upstream 401. Its token refresh goes to the gateway's gate-hook route (`CODEX_REFRESH_TOKEN_URL_OVERRIDE`), never to auth.openai.com. The relay renews the broker's sign-in with one forced refresher pass, shared by every seat within a minute (a waiting refresh holds no gate-hook connection slot; at most 16 wait at once), and answers with no token, so the seat retries with its placeholder and the gateway sends the renewed token. An unknown key gets `invalid_grant`; a failed renewal gets a 503 naming why. The placeholder's refresh token is now the unit's key, and its JWT carries a placeholder user, so codex keeps its network policy after the reload (core#997). Every codex container seat also switches off its non-model calls with codex's own config keys: analytics, Statsig metrics (ab.chatgpt.com), the apps MCP server, the plugin system (seats install no codex plugins; their skills come from `CODEX_HOME/skills`), and the ChatGPT backend base (a closed loopback port). A seat's session no longer makes refused CONNECTs to chatgpt.com or ab.chatgpt.com (core#1478). Host seats are unchanged. (#1788)

  - A steering rule whose evidence spans the parts of a large change (the code in one part, its test in another) no longer holds on every re-check. When every part was read and none broke the rule, and the parts named the files they needed, the rule is judged again on the whole diff of those files together in one call. A rule whose pages were not all shown or answered still holds. (core#1278 item 4) (#1787)

  - ToolActivity frames carry the launch's seat key as cli (core#1786) (#1790)

  - Hand every seat push to the nopush helper; state what a repository's own rewrite can still do (#1793)

  - Run-cost refuses an unarmed launch; behavioural re-entry claim test; Windows flake (core#1343, core#1780, core#1730) (#1798)

  - A lost PA review result and a first-try managed-hooks refusal get their gates (core#1748, core#1740) (#1797)

  - Estate 0.35.10; AnyStore forwards the semantics restore so a re-extract keeps requirements (core#1668) (#1796)

  - A scoped KEPT names each file listed as not shown, or it does not count (core#1791) (#1802)

  - Stderr redaction, k8s NUL arg refusal, 0700 facts dir, push-URL filter gaps, gw test flake (#1804)

- **core-ts 0.15.48** — 2026-11-22 — patch release on the train-11 cut 7c8ef169, carrying 59 PRs since 0.15.47: #1644, #1645, #1646, #1647, #1648, #1649, #1650, #1651, #1652, #1654, #1655, #1656, #1658, #1659, #1660, #1661, #1664, #1665, #1666, #1669, #1670, #1671, #1672, #1675, #1676, #1677, #1678, #1679, #1680, #1684, #1685, #1686, #1687, #1691, #1692, #1693, #1694, #1695, #1696, #1697, #1704, #1705, #1706, #1707, #1710, #1711, #1712, #1713, #1723, #1725, #1726, #1727, #1728, #1729, #1732, #1733, #1741, #1745, #1749.
  The entries below were written from each PR's changelog entry (the PR title where it had none).

  - Answer-only turns (crew's standing-order parse, data-source ask and detect-shape) now run tool-less. The gate hook and the MCP broker refuse every tool call, claude launches with `--tools ""` and pi with `--no-tools --no-mcp`, other seats are refused on the host floor, and a host launch drops the daemon's inherited environment. Gate protocol 4. (core#1257) (#1686)

  - The learn workflow's research reads the web only through the job's web source. With none, it reports "research: no web access" instead of falling back to curl. (core#1362) (#1686)

  - Kubernetes runner: engine images are loaded into kind and k3s (containerd) nodes before use, and an unknown store or failed load refuses the seat with the fix (#1398). Seat images are inspected by reading their export as data, with no helper container (#1440). Seats run an immutable per-id tag of the inspected image (#1423). On WSL2, a checkout under /mnt/<drive> is refused with the fix (#1102). (#1692)

  - Kubernetes runner (#1395, #1413): a run's judge calls reuse one warm judge pod per judge seat. The pod is killed, proven quiescent and wiped between calls. Rule-check passes no longer pay a pod start per batch. (#1695)

  - Added: `unregisterRepo` removes a repository registration when no live run, mapping lease or project uses it. It refuses with `repo_in_use` or `repo_in_project` otherwise, and leaves the checkout and its graph on disk (wicked-crew#1230). (#1696)

  - **Editor conformance:** `Core.runEditorConformance({packRoot, timeoutS?})` runs crew's install-time conformance cases in the same one-port OS jail as the review-time step (garden `--engine`). Any host that cannot jail it gets a refused record (`unjailed_host`), never an unjailed run (wicked-crew#1389). (#1704)

  - **Install consent:** the consent frame carries `consentAsks`, the permissions each editor in the install plan asks for (wicked-crew#1424). (#1707)

  - Team advice: on the automatic floor-retry round, a worker can answer unrelated advice `DEFER`. The finding goes to the hand-off review unaccepted, with no hold round or council in that attempt. The hand-off reviewer must rule on each deferred finding by its id. A DEFER on any other attempt reads as DECLINE (#1206). (#1712)

  - Read API: `Core::session_detail(id)` / core-ts `sessionDetail(id)` reads one run's session and units off the actor, or `null` for an unknown run, so a run page's poll no longer folds the whole store (#1346). (#1733)

  - k8s arms cost less (core#1441, core#1463): (#1678)
    - A read-only repository (an All-repos chat) is copied into a replica once and re-sent only when it changes, using stamps keyed by a per-process secret in the sync pod.
    - The replica `.git` is updated incrementally after a new commit.
    - A published skills generation is signed by its identity.
    - The pids probe runs at daemon boot.

  - Tests: the sign-in state machine's tests run on the in-memory transport, and the Docker test transport is deleted (#1438). Pod-live parity proofs for the Claude fence, the hook relay and gateway credential routing, plus a gateway-config adoption test (#1439). (#1691)

  - Tests: the gate_hook scan-budget test counts the scan's work instead of timing it (#1293). The team_gate reopen tests wait for the old actor to exit instead of sleeping (#1305). (#1726)

  - Tests: loopback and PTY tests skip loudly inside the seat sandbox (`SKIPPED (seat sandbox denies …)`, counted) and fail as before with `CI` set (#1068). (#1728)

  - fix(k8s): a seat can no longer hide its own tracked edits from the write-back by untracking them first (the protected set comes from the host's copy-in snapshot), and an oversized skip list is refused with a clear error while skip matching stays linear and cancellable (core#1517). (#1644)

  - fix(redact): config-command redaction no longer crosses `)` or a newline, finds a second config command after `$(...)`, and cuts a value after a secret-named key; `git push -u origin`, `mkdir -p`, `env -u` keep their operands; bare GitHub/AWS/sk-/Slack/GitLab/npm tokens are cut (core#1589, core#1575, core#1643). (#1645)

  - Fixed: the pinned validator's author is no longer re-admitted as judge when its seat is a quoted wrapper path or the unit's frozen launch ran it (core#1528). (#1646)

  - A disk-full death is now terminal when it happens in the identical retry or the excluded run inside the floor's decision, or in the check's own log capture: the check is reported as an environment failure (could not run), not a restart or an unseparated red base (core#1627). (#1647)

  - Fixed: the default host floor now denies a seat's writes to the engine's own stores (repo graphs and the registered state-home entries), so a seat can no longer replace `estate.db` (core#1626). `project-graphs` and the governance logs stay writable by design. (#1648)

  - fix(gate): the launcher passes its resolved governance root (`WICKED_GOV_ROOT`) to every hook env, so the hook's evidence fence and the decisions path can no longer name different roots (core#1636). (#1649)

  - Seat prose no longer records a bare well-known secret token: event wire/log, unit denials, stored outputs, gate prompts/answers and run memory pass through the one redactor (core#1643). (#1650)

  - Host floor: the seat's gate hook now goes through the host relay and the governance root and settings file are read-only to the seat, so a seat can no longer rewrite its own decisions log (core#1621). (#1651)

  - fix(gate): an unwritable governance root (for example an absolute but read-only HOME) is now named once at daemon start, with the remedy (a writable HOME or `WICKED_GOV_ROOT`, then restart). Every governed unit is refused with that same reason instead of an unnamed "Permission denied", and there is no silent fallback to temp (core#1620). (#1652)

  - Live seat output no longer leaks a secret that the stream splits across two chunks: a redacting carry holds a short tail and releases only text the matcher confirms, before both the raw and the throttled live streams (core#1653). (#1654)

  - Repo graph: a symlinked `estate.db.writer.lock` (or its SQLite sidecars), `-wal`, `-shm` or `-journal` is refused for read and write like a symlinked `estate.db` (#1599). The checkout re-index and a launch's base index now report it as a named error instead of failing inside the indexer (core#1603). (#1655)

  - Floors on one repository now run one at a time: a second floor on the same repo waits (visibly, cancellably) for the first instead of building a second fresh cargo target beside it (core#1604). (#1656)

  - **core-ts release: the npm publish is resumable (#1556).** A re-run or `workflow_dispatch` of `napi-release.yml` from a `core-ts-v*` tag whose publish already went through, fully or partly, now skips the packages npm already has (`scripts/npm-publish-resumable.py`), publishes the rest with main last, and fails naming any package still missing. A probe that is not a clean E404 or a matching version counts as a failure, never as a skip. The registry wait, lockfile re-stamp and draft Release jobs then run as usual. (#1658)

  - **Floor: the Kubernetes pod floor's tree copy is converted like a checkout** (core#1422). On macOS the pod floor copied raw git blobs, so `.gitattributes` `text`/`eol` rules (for example `*.cmd text eol=crlf`) were never applied, and a line-ending test failed on head and base alike. The pod copy-in and the fill pods now use the host floor's conversion (`--attr-source` + `cat-file --filters` against a private repository with no filter driver or hook). Symlink targets stay raw. `FLOOR_POLICY_VERSION` 15 re-runs cached base results. (#1659)

  - A judge-only re-run carries the reviewed team record instead of re-running the final pass (#1396). (#1660)

  - Fixed: a registered repo's code graph now follows the repo, not its resolved filesystem path. Moving a checkout behind a symlink, moving the home directory or remounting a volume no longer orphans the graph or forces a full re-index. Repos registered before this release keep their current graph directory, which is pinned on the record at the first boot (#1419). (#1661)

  - **k8s write-back skips are decided from host facts only (core#1535).** A root with no repository on the host honors no left-out path, so a planted `CACHEDIR.TAG` in the QE evidence or notes root no longer hides files. A skip covering a file that the unit's incoming commit tracks is refused. Host links kept through a folded alias are link-checked. A host-tracked file that the seat untracked and ignored comes back instead of reading as a deletion. A limit refusal names the file, not the end marker. (#1664)

  - **Fixed**: a seat on a partial clone (`git clone --filter=blob:none`) is refused with `partial_clone`, which names the missing objects and the fix (`git config --unset remote.<name>.partialclonefilter`, `git fetch --refetch <name>`, or a full clone), instead of `copy_in_refused` blaming file size (#1497). (#1665)

  - fix(gate): a daemon on a non-default state home (`--db` outside `~/.wicked-crew`) now keeps its governance files in `<state home>-core-gov` instead of the shared `~/.wicked/core-gov`, so one daemon's boot sweep can no longer remove another daemon's run directories. The default daemon's root is unchanged; `WICKED_GOV_ROOT` still overrides (core#1663). (#1666)

  - Gateway observation (core#1546 items 2-4): a launch reads as observed only from complete gateway evidence of its own run. A redacted request keeps its endpoint envelope; a replaced pod, more than one restart or a failed log read makes the launch unobserved; launch nonces are full UUIDs and records from another run are dropped. (#1669)

  - A partial clone's seat refusal pauses the unit once at a failure gate (environmentRefused) naming the clone, its remote and the fetch fix, instead of failing over seat by seat (core#1667). (#1670)

  - k8s arm failures keep their evidence: earlier attempts' diagnoses, the last pod snapshot on an API error, and the arm detail for every k8s refusal class. A run's namespace is created under its lifecycle lock, and `pod_not_ready` no longer claims a pod was created (core#1541). (#1670)

  - Rule check: a rule skipped on a judge-only re-run is not asked again when the tree moved, and a skip survives a retry of the same step on the same change (a later ruling naming the rule reopens it) (#1374, #1345). A rules hold now also names a judge-unavailable hold behind it. `judgeRerunRequested` carries the skips (#1444). The deliver step no longer tells the judge a deferred rule "applies" (#1306). POL-2101's record clause reads only creator steps that changed code (#1316). (#1671)

  - Judges: every engine-internal session started for a run (rule-check judges, the default judge, triage, re-probes, ballots, member turns, the send-back re-plan) carries that run's id, and cancelling the run now stops them (#1413, #1278). (#1672)

  - Gate answers commit in one store transaction with the state they arm; a plain approve that re-runs QE over a non-verdict spends the same redo budget as `retry_qe` (#1313). (#1675)

  - Approve at a triage gate dispatches a fresh attempt (#1319). (#1675)

  - `operator_judgment` answers the triage gate of a failed tool check, recorded as "tool check overridden by operator" with a required rationale (#1318). (#1675)

  - A stale gate answer emits `gateAnswerRefused` and changes no state (#1038). (#1675)

  - qe-author-tests verify counts a failure as main's only when the same tests fail on the run's base (#1320). (#1676)

  - A re-run that asks only some layers again can no longer approve over an earlier denial that still stands (#1062). (#1676)

  - Judge and evaluator independence (core-C1). Every evaluator, QE reviewer, judge, rule judge and council exclusion now uses one identity: the seat key plus the provider the seat's launches were observed calling, in both directions. (#1677)
    - review-change's semantic check never sits on the reviewer's seat, and its required judge runs.
    - The bus judge path uses the same admission, rotation and disclosures as the inline path.
    - Floor fixes and re-judges carry the work's observed providers.
    - `judgeCoverage` names a sole independent judge and the seats that share a provider (core#1366, #1540, #1057, #1288, #1594, #1546).

  - Fixed: a domain-extraction run keeps the repository's code graph at its own base until it ends. Another launch on the same repository no longer re-indexes it to a different base; a second mapping at a different base is refused and names the run holding the graph (#1230). (#1679)

  - Fixed: a run resumed or approved while the repository's checkout is being re-indexed waits for the index to finish before its next step starts, instead of reading a half-written graph (#1369). (#1679)

  - Fixed: a domain-extraction `extract` step that writes no rules file for its page now fails at its own gate, instead of passing to a review of nothing; a later page can no longer pass on the previous page's file (#1232). (#1680)

  - Fixed: a domain-extraction run's agent steps may change only `.wicked/domain/` and `coverage-report.json`; a step that changed anything else is stopped at its gate with each path named (#1344). (#1680)

  - Added: host Tool steps receive `WICKED_UPSTREAM_AGENTS` naming the seat that ran each agent step they depend on, so applied rules are authored by the seat that stated them (wicked-garden#1364). (#1680)

  - A capped review (`review_adjudication`) lands with your reason while its open steering rules can be skipped. Each open rule is recorded as skipped with that reason, and the review round does not run again (#1683). A broken error or critical rule still refuses the Land. (#1684)

  - Fixed: a power run's checkpoint no longer fails closed to rigor highest when the repo watcher re-indexed a checkout that is clean at the run's base commit (core#1681). (#1685)

  - Fixed: MCP server, editor plugin and scaffold plans run one security review at the top band instead of two; the preset's specialist review is the floor's security review (core#1682). (#1685)

  - Gate hook: a path's `..` is taken after the links before it are resolved, as the kernel does (unix). (core#1469) (#1687)

  - Gate hook write scan: a `<<` inside a multi-line string is no heredoc, a quote inside a data body no longer hides the next command, a body a shell runs is scanned as a script, and a leading `cd` settles later writes only when the operand scan completed. (core#1470) (#1687)

  - Kubernetes runner (#1423): (#1693)
    - Ignored host links are re-checked when a write-back changes a link.
    - Session scope cleanups are retried until they succeed, and the boot sweep prunes scopes a crashed engine left.
    - A retired check leaf deletes its target claims.
    - A newly created run namespace is rolled back when its policies fail to apply.
    - `node_modules` stays out of the pack plan, and its mount destination is prepared.
    - Per-run claim count and storage quotas, with idle-leaf eviction.
    - Boot-sweep liveness follows run status, not worktree retention.

  - Kubernetes runner (#1423): (#1694)
    - Gateway access records survive a gateway pod replacement during a launch; any gap keeps the launch reported incomplete.
    - A timed-out key-confirmation exec is cleaned up in the gateway's writer sidecar.
    - The engine's cluster token is renewed on a timer, so an idle daemon's token no longer expires.

  - **Requirements:** a re-map keeps a requirement whose code left the index, flagged `unindexed`, instead of dropping it (#1446). The requirements read returns a typed `satisfied_by` link per requirement: symbol, name, file, kind and confidence (#1483). A build records `metadata.product_only` that a read never relabels (schema bundle 1.3.2, #1236). Structural units no longer list placeholder requirements (#1239). Coverage follows estate's current mainframe vocabulary: no `cics_program`, `reads`/`writes` edges, and the new structural tags (#1372). (#1697)

  - Register k8s-replica-git so a k8s seat arm no longer refuses every later launch (#1699). (#1705)

  - Prose on a red base passes; a boundary deny names its path; launch rules know pack fit (#1701, #1702, #1703). (#1706)

  - Power mode: a QE FAIL's reviewer reason now reaches the builder's send-back and the gate card (#1475). The first build turn is briefed from the authored task and this attempt's notes, a repeated note re-emits its amendment, and nested notes survive (#1520). Failed test runs count toward struggle, a turn with no marker hands off, and the intake QE plan's mandatory phases join the floor (#1178). test-analysis and validate-docs keep their research step (#1255). Boot supersedes the interrupted attempt of a run reconciled to awaiting_human (#1585). (#1710)

  - Fixed: a provider content refusal is recognised only in the CLI's own error frame (codex's refusal sentence, or Claude Code's `API Error:` refusal, including 2.1.311's "safeguards flagged this message"). A seat that quotes those words is no longer failed over. A failed unit now keeps its stderr, so a refusal printed there reaches the classifiers (core#1612). Added a test that a judge seat out of usage is benched as quota_exhausted and drops out of the re-judge seats (core#1069). (#1711)

  - Floor: a cancelled, reassigned or shut-down launch stops its repo-checks floor on every runner (wrapped, ACP, PTY). The floor is keyed by the launch, so a resume never revives an old floor. No check starts or is reused after the stop, and a check's exit after the stop is not taken as a verdict. A resumed floor's note names why the earlier one stopped (a newer launch, a cancel, a restart). Abandoned base asides are reclaimed before the disk guard reads free space, the run's last floor drops the container base target claim, and on Windows the disk guard reads free space and directory junctions are removed (core#1533, core#1542, core#1544, core#1545, core#1151). (#1713)

  - **review:** a retry of a review never re-picks a seat its gate found calling a provider of the work's authors; the finding is kept on the step, so it holds after a restart. When no other helper of the run can review the work, the gate no longer offers Retry: it says no distinct reviewer remains, why, and which helper outside the run could review it (#1719). (#1723)

  - napi-release's lockfile job drops and re-pins the five platform entries, and fails unless each has the released version, tarball URL and integrity (#1551). Its comment no longer describes version-less stubs (#1252). (#1725)

  - Bus: an open of one bus file no longer blocks other bus files in the same process; opens take turns per path (#887). (#1727)

  - **Fixed:** a domain map's extract attempt is no longer failed over as a worker error when the engine, not the seat, failed it after the seat ran (a seat pod's result lost in settlement, a seat-credential scan). Every failover event names its cause (core#1722). (#1729)

  - **Fixed:** a domain map's extract page that states only part of its worklist is asked for again once with the count, and if still partial goes on with "stated N of M" disclosed. It no longer passes as a whole page (core#1724). (#1729)

  - Repo-checks floor: a running check is stopped when the host's free disk falls under `WICKED_FLOOR_STOP_FREE_GB` (default 5 GiB, capped at the admission minimum), as an environment refusal naming the free space, so a build can no longer fill the host's disk (#1731). (#1732)

  - Fixed: on the k8s floor, validator judges arm again. The warm judge guard no longer refuses the judge's own tree as a write root, and a refused warm arm falls back to a true cold arm (W24, a regression from #1695). (#1741)

  - fix(k8s): a container claude seat's temp is the container's `/tmp`, never the unit's tree, so Agent-tool task links no longer refuse the pod write-back. A result lost in settlement pauses at the failure gate with its whole reason and never fails the run (#1743). (#1745)

  - Fix: a change holding a binary file no longer leaves its steering rules unchecked. The rule judge's prompt reached the seat as `<string-with-nul>` and the judge answered without its verdict block (#1746). Follow-up filed separately: the container floor silently replaces any NUL-holding argument with `<string-with-nul>` instead of refusing. (#1749)

- **core-ts 0.15.47** — 2026-11-20 — patch release on main 0105ea07, carrying 27 PRs since 0.15.46: #1590, #1597, #1598, #1599, #1600, #1601, #1606, #1607, #1608, #1609, #1613, #1615, #1623, #1624, #1625, #1628, #1629, #1630, #1631, #1632, #1633, #1635, #1637, #1638, #1639, #1641, #1642.
  The entries below were written from each PR's changelog entry; the PRs that edited this file themselves (#1590, #1597, #1598, #1599, #1613) keep their entries further down.

  - **A rule-dispute arbiter stays distinct from every author, including benched seats (core#1531).**
    Carried disputes exclude every recorded author binary, even one equal to the original judge's key,
    and resolve creator, author and launch exclusions against the full registry while requiring the
    arbiter to remain in the live pool. An arbiter ballot that returns no answer now reports
    "0 of 1 answered"; the decision-frame docs describe the single-arbiter path.

  - **Judge independence recovers after a daemon restart and a repeat-page reset (core#1593, core#1549).**
    When a cold judge search finds no independent provider, the pinned and default rotations retry once
    with excluded team monitors re-admitted and disclose a monitor's verdict. A fresh repeat page keeps
    unique attempt keys while treating its cleared provider history as known empty; legacy records and
    launches awaiting observation still count as unobserved.

  - **Provider content refusals fail the unit over to the next eligible seat (core#1492).** Recognized
    Codex and Claude refusals with a nonzero wrapped CLI exit skip failure triage and use the existing
    failover ladder, preserving the refused transcript without benching the seat. With no eligible
    seat left, an attended run parks at the dead-seat gate for reassignment. The gate's failover note
    names the refusal ("`codex` refused this content; moved to `pi`").

  - **Floor disk admission waits for a slot while other floors run (core#1560).** Below the free-space
    minimum plus 20 GiB per in-flight floor (`WICKED_FLOOR_PEAK_GB`), admission waits for a slot release
    and periodically rechecks free space. `WICKED_FLOOR_ADMIT_WAIT_S` bounds the wait (default 900 seconds,
    maximum 3600); at the deadline the floor is admitted anyway. Only free space below the minimum
    (`WICKED_FLOOR_MIN_FREE_GB`) causes a disk refusal; `0` turns the guard and wait off. Cancellation
    stops a waiting floor. Slots span retry passes and cleanup, and every release wakes waiting floors.

  - **Demo review requires the survey sheet.** Record receipts now require `review/survey.png`, and review instructions report `COULD-NOT-RUN` when a required sheet is missing or `contact_sheet.py` answers `COULD-NOT-RUN`, never `PASS` or `accept`.

  - Fixed: reading a run's gate no longer creates or chmods seat config directories; only the sign-in roster prepares them (core#1522).

  - A floor refused for lack of disk, or a check that dies at disk-full, is now its own outcome: recorded as could_not_run with the free GiB and the minimum, not retried, and the gate says to free disk space instead of advising an OS sandbox tool (core#1611, core#1605).

  - Fixed: the cold-provider monitor retry now re-admits team monitors for Evaluator units whose creators were excluded, keeping the creators excluded (core#1610).

  - ### Fixed

    - **Per-run governance files survive macOS temp purges (core#1430).** Decisions logs, settings, policy databases and gateway records now live under `~/.wicked/core-gov/<run>` (HOME, else USERPROFILE; empty or relative values are skipped), with a temp fallback only when no usable home exists. A run in flight across the upgrade re-arms on its next attempt (the old temp dir is not read). Gateway record writes recreate a vanished parent directory, privately. At daemon start, governance dirs older than 14 days whose run is not live are removed.

  - Test flakes fixed: code_graph indexer stubs no longer hit ETXTBSY on Linux (#1561); the ask actor frame wait is a 60 s guard (#1576).

  - Fixed (security): a seat no longer has write access to its repo's code-graph directory, so it cannot overwrite `estate.db` with a forged graph (core#1602). The graph is read-only for seats and is switched to DELETE journal mode when a seat launches.

  - A team re-plan keeps a retained unit's repeat-page observation reset, so the next dispatch no longer reads its history as unobserved (core#1610, W4).

  - Tests: governance tests write only under a temp root (`WICKED_GOV_ROOT` seam); the home lookup and the 0700 run-dir mode are now covered (core#1618, core#1619).

  - Fixed: an Apps publish consent gate now lists only the answers the engine will accept, judging the QE backstop on the current worktree tree (read without writing to the repository) instead of the QE record's tree (#1534).

  - A floor waiting for a disk slot now says so, with its reason and the time waited, in the run's floor note (core#1616).

  - Fixed: the engine role can read events in run namespaces and a failed events read is said in the pod_not_ready diagnosis; a plain `operation timeout` container error waits instead of refusing; the pod diagnosis keeps its conditions and 5 events past the old 400-byte cap; events order by their latest occurrence (core#1529, core#1532).

  - A run parked at the dead-seat gate now re-probes its due sign-in or quota bench and resumes on the seat once it answers, instead of waiting for a manual reassign or approve (core#1513).

  - A steer queued while the running unit's record is unreadable is now refused with a clear error instead of reaching another step (core#1520).

  - Rule check in parts: `waves` in the report now counts the serial part calls, so a 5-part batch is 5 waves of wall time, not 1; the no-omission parts test now rejects dropped duplicate lines (core#1524).

  - Fixed: a bench re-probe approval of a dead-seat gate is recorded as `engine:bench-reprobe` rather than `engine:power-handoff`, and a panicking re-probe no longer stops the run from being re-probed (#1640).

  - Fixed: floor admission no longer counts running floors' used disk twice, so more floors run at once on a small host (core#1617).

  - **Read-only Bash pipelines can read skills with sed substitutions and transliterations (core#1494).**
    Fully parsed stdout-only scripts no longer turn a read-root `cd` into a boundary write; writing or
    unparsed scripts remain refused. Boundary-denial cards now name the refused path and command,
    with secrets redacted and details capped.

  **Security-review round (final).**
  - *Bracket expressions (introduced, W16).* `field` and the `/re/` address now skip a `[...]` whole only when every sed agrees where it ends; a delimiter, backslash, newline or nested `[` inside one, or one never closed, is "may write". Both reviewer scripts (`/[/s|]/w evil1||`, `s#[#]#g;s.#w evil2.x.1`) and a `y` with a bracket are in the may-write and cd tables; `[0-9]`, `[a-z]*`, `[^ ]` stay reads. `[` and `]` are refused as delimiters.
  - *#1634.* `collect_bash_write_targets`' sed arm now adds an unresolved write target whenever `sed_may_write` flags the script (in-place flags set aside, so an in-tree `sed -i` is unchanged). `sed -n 'w /outside/x' f`, `sed -n '1e touch /outside/x' f`, `s///w`, `-f`, and `-ni` are blocked with no `cd` (advisory block, as every unresolved write target). Red test: `a_writing_sed_is_judged_without_a_cd_and_a_reading_sed_is_not`.
  - *Operands (found by the Windows CI job on the first push of this round).* `sed_may_write` failed closed on every non-plain word, so with the check now running without a `cd` a Windows path operand blocked a read-only sed (`sed_inplace_and_rm_creator_boundary_ir_item5`). A non-plain word is now tolerated only as a FILE operand starting with a literal alphanumeric, `/`, `.` or `_` (also inside a quote); `$x`, `` `…` ``, `{-i,f}`, `*`, `~` and a leading `-` still fail closed, as do non-plain script and option words. Known limit: `sed -n 1p "$f"` (operand starting with `$`) is blocked, because `$f` may expand to `-i`.
  - *Redaction of the logged command (question 3).* `seat_text` is `tool_activity::redact` only: it does not cap, so the logged `obligations[1]` copy is uncapped (only the card text is capped by `refused_command_record`). Redaction is by context, not token shape: auth/secret-named headers, `NAME=value` / `--name value` where the name says secret, JSON secret keys, `-u`/`-p`/`--user`, URL userinfo, config-CLI secret words. A bare secret with no such context (`echo ghp_...`, a literal `AKIA...`, `sk-...` as a plain argument) is not redacted. Not fixed here.

  **Round 3 (security review).**
  - *Unquoted expanding operand (W16, introduced by `plain_operand_start`).* An unquoted non-plain word holding `$`, a backtick or a quote is no longer tolerated as a file operand: the shell can split it (`x=' -i'; sed 's/a/b/' f a$x`) and GNU sed reads an option after an operand. Still reads: a whole double-quoted word whose first character inside is safe (`"a$x"`), and an unquoted word whose only specials are `\`, globs and braces starting with a literal alphanumeric, `/`, `.` or `_` (Windows `C:\dir\f` included). Tests: may-write `a$x`, `a$(echo -i)`, ``a`echo -i` ``, `a'$x'b`, and the no-cd boundary case with `x=' -i'`; reads `"a$x"`, `C:\dir\f`, `a*`, `b{1,2}`.
  - *`-l` (W4).* BSD sed's `-l` takes no argument, GNU's does; `-l` is now an unknown option (may write) instead of a cluster arm that consumed the next word as its value. `sed -n -l '/x/w evil' p` and `-nl` are in the tests.

  **Round 4.** A whole double-quoted operand also word-splits when it holds `$@`, `${arr[@]}` or `${!name@}` (`set -- x -i; sed 's/a/b/' /outside/file "a$@"`), so it is now tolerated as a file operand only with no `$`, backtick or inner quote, the same rule as an unquoted word. Known limit: `"a$x"` and `"$f"` are blocked. Tests: may-write `"a$@"`, `"q${arr[@]}"`, ``"a`echo -i`"``, `"a$x"`; reads `"C:\dir\f"`, `"./c d"`.

- **CI: the selftest pin moves to wicked-ci 3bd45ae (the advisory verdict now concludes, wicked-ci#76/#81).** The selftest job grants `checks: write` so the called workflow can publish its verdict check run; the advisory job still never blocks a merge.

### Added

- **A power run sends a delivered PR's red required check back to Build (crew#1623).** When the deliver script's trusted verdict is
  `checks_failed` (the PR is open and a required check is red), the deliver-refusal gate is answered by the same hand-off send-back as a
  review's NOT-PASS (`engine:power-handoff`), carrying the failing job's findings, and it spends the same `MAX_HANDOFF_ROUNDS` budget. With
  the rounds spent, `checks_unknown`, or a phased run, the run stays parked at the gate for the operator. A send-back an operator answers on that gate (red checks) also reaches the creator instead of re-running deliver.
- **The engine runs a run's repository checks on a rebased tree on request (crew#1493).** `check_run_tree` /
  napi static `Core.checkRunTree(runId, workdir, repoRoot, baseCommit)`: the verify floor the deliver re-verify runs,
  on a guarded checkout of exactly the tree `workdir`'s `HEAD` commit holds (a container floor checks that tree), held
  to it, measured against `baseCommit` (the full id of a commit, an ancestor of `HEAD`; a failure the floor can
  attribute to that base is excluded, an inseparable one still denies). It runs the repo's checks as the engine floor
  resolves them: a current base build guide takes precedence over detected tests in the directories it covers (a guide
  with only a lint check runs lint only); elsewhere the full test command runs where one exists. Which checks ran, and
  where each came from (the guide or detection), is `report.checks[].name` / `.source`. It runs under its own floor id (a finished run's cancel never refuses it; its namespace is released
  after). Resolves `{head, tree, base, passed, checksRun, report}`; inputs that do not name a rebased worktree of
  `repoRoot` are refused before any check runs, and a refusing floor, or one that ran no check but provisioning,
  reads `passed: false`. crew uses it to re-deliver a finished run's conflicting pull request without pushing an
  unchecked tree. Additive binding; no actor or `LaunchSpec` change.

- **The engine publishes every answer an open gate takes** (studio#1170, crew#1512). `Core::gate_actions` /
  napi `gateActions(runId)`: per open gate, each answer's token, what it does at this gate (`intent`), whether it
  takes a note, a reassign's seats (benched ones flagged), a rule skip's rule ids, and whether a plan answer names its
  revision. Each candidate is run through the decision path's own pre-checks (`refuse_before_resolving`,
  `plan_answer_refusal`, `parked_reseat_refusal`, now shared with the decision path), so the list is the accepted set.
  `tests/fixtures/gate-actions.json` pins one list per gate shape for the consumers' contract test.

### Fixed

- **Tests account for container-floor limits and actor ordering (core#1489).** Gate the voice hand-off test on an armable floor, check the send-back draft's held state without a render jail, flush ask events with Ping, and await shutdown subscriber disconnection directly.
- **Repo graph resolution refuses symlinked databases and key directories (core#1554).** Readers only
  resolve a regular file checked with `symlink_metadata`; indexing refuses a linked key directory or
  database with `PermissionDenied` naming the linked path.

- **Runtime recovery preserves an evaluator's FAIL before retrying a turn (core#1538).** A failed
  process attempt with a parsed `VERDICT: FAIL` now completes before runtime recovery sees it,
  on both the first attempt and every retry. The FAIL reaches the gate instead of being replaced
  by a later retry's PASS.

- **A valued global flag before a config CLI's subcommand, and an .npmrc auth key after a secret-named word, no longer
  hide the secret value (core#1580).** The tool-activity redactor now also masks `npm --userconfig ci.npmrc config set
  //registry/:_authToken V` and `aws --profile p configure set aws_secret_access_key V`: a second command head, which
  allows flags that take a value before `config` / `configure`, is added to the unchanged one, and both heads' cuts
  are merged, so nothing masked before is unmasked. For the added head only, a newline after the subcommand and a `)`
  end the command (the next line, or the words after `$(…)`, are commands of their own). A scoped `.npmrc` AUTH key
  (`//host/:_authToken`, `:_auth`, `:_password`, quoted or not) now also takes the next word when a secret-named word
  precedes it (`npm config set registry https://auth.example.test/ //h/:_authToken V`; the key word is cut as before,
  and now the value too); `:certfile` and `:keyfile` hold paths, so their values are kept. The earlier entry's
  "wherever the flags sit" covered valueless flags only.
  Known limits (each in core#1589, all present on main's matcher, which this change leaves as it was): a quoted `)`
  in a value ends the added head's scan (`… registry 'https://example.test/(v1)' //h/:_authToken V` keeps `V`), a
  second command after a `$(…)` is not read as a config command (`out=$(aws … get region) aws … set
  aws_secret_access_key V` keeps `V`), and a pair whose key is not an `.npmrc` auth key after a secret-named word
  earlier in the same command is read as before (each W10); on main's head the word scan runs across a `)` and a
  newline, so `$(aws configure set aws_secret_access_key V) echo token READY` masks `READY` and `aws configure` plus
  a newline masks the next line's words (W8); a flag whose value starts with `-` is not skipped by the added head
  (W6).

- **A review-FAIL send-back no longer strands the judge when the only other seat shares the creator's provider (core#1592).** The monitor and creator exclusions counted a seat as a judge by name, so codex (a team monitor that raised a finding) was kept out for the sake of a seat the engine had already seen calling the creator's provider, whose approval the independent-judge search then refused: no judge, a `judge_unavailable` gate. A seat known to share the work's provider no longer counts as a judge there, so the monitor is re-admitted, disclosed. The refusal names the work's providers and what each refused approver was seen calling.

- **A daemon restart no longer releases a held power-run pause (core#1581).** The pause wait lived only in the
  worker's memory: the boot redrive (`redrive_executing_sessions`) re-dispatched a paused run's build unit, and its
  next checkpoint wrote `power.pause = None`, with no operator answer. The persisted `power.pause` is now the pause's
  source of truth for every kind (destructive step, sensitive new dependency, struggle, spread). A held run is never
  redriven, resumed or reassigned past it (a reassign is refused with a conflict until the pause is answered) and is
  not reported as an orphan, so after a restart it stays executing with the same pause card; the attempt the restart
  interrupted is superseded, so the replayed task's synthetic failure applies as stale (except for a run that boot
  reconciliation moves to `awaiting_human`, which keeps its attempt unfenced: #1585). Only a run in power mode is
  held: a pause an older engine kept on a run switched to phased mid-turn is cleared on redrive or resume, and that
  run redrives as before with no pause card. No checkpoint clears a held
  pause (a turn end waits on it), every advance stops at one (a team transport gate's answer included), a superseded
  attempt's checkpoint is stale (it stops that worker and opens nothing), and a run switched to phased opens no new
  pause. Answering it (`POST /runs/:id/power/pause`), or switching the run to phased,
  records the answer and, with no worker left waiting, resumes the run once from its cursor under a fresh attempt.
- **Every container seat kind gets the project graph's read mount, not only Claude (core#1571).** The READ-only
  mount of a bound project graph's directory (`project-graphs/<id>/`) came only through the Claude gate-hook
  environment, so a Codex or pi container seat got none and its project chat could not read the graph. The mount
  is now derived from the unit's governance for every seat (`seat_read_roots`). A repo graph's key dir is
  unchanged: every governed seat already gets it as a write root (core#1554 makes it read-only after estate
  0.35.7). The project-graph grant's doc no longer calls it "read AND write".
- **The redactor cuts the secret shapes it missed, and every deny print that quotes a reason or a cause is
  redacted (core#1577).** These survived the one tool-activity redactor and reached the decisions log through the
  fence recorders:
  - a bare token as a URL's userinfo, `https://TOKEN@host/…` (a user name alone is cut too; an `@` after `/`,
    `?` or `#` is not userinfo and stays);
  - a config CLI's secret values (`npm config …`, `npm c …`, `aws configure …`, `git config …` and the like):
    every `<key naming a secret> <value>` pair up to the end of the command (an unquoted `|`, `;` or `&`; a quoted
    one does not end it), wherever the flags sit, a flag's own secret-named value (`--profile prod-auth`) not
    taken for the key; a bare `config` word (`rg config …`) is not a config CLI;
  - a spaced or quoted-key `name = value` line (an AWS credentials or `.npmrc` line);
  - `--user=…` and the attached `-uuser:password`;
  - a value spelled as several abutting fragments (`'a'b`, `"a\"b"`, `a\ b`), now read as one shell word (a
    quote after a bare start is not taken in, so `echo 'TOKEN=v' && …` keeps the rest of the command);
  - a value after a shell line continuation (a backslash, optional blanks, then a newline), joined first as the
    shell joins it.
  The same redactor now cuts them, for the wire and the log alike. The infrastructure-cause
  `wicked-governance: DENY (…)` prints (a store open, a policy select, a rule recall failure) now go through
  `seat_text` too. A source scan, judged with whitespace removed, fails any positional deny print whose argument is
  not exactly one `seat_text(…)` call, and any named one that interpolates more than a constant. Known limits:
  - a spelling built to dodge a literal scan (a quoted option name such as `'--user'`, or a URL whose userinfo
    alone is quoted) is not cut;
  - an attached `-pVALUE` is not cut, because it cannot be told from a flag cluster (`-pR`, `-pv`);
  - a config key whose name merely contains a secret word has its value cut (`init-author-name`,
    `credential.helper`);
  - a continuation inside single quotes is shown joined.
  The accepted `-u` / `-p` over-redaction (core#1575) is unchanged. Diagnostics that print an I/O error inline
  (`could not read tool call: …`) are not reasons and are unchanged.
- **A refused command is redacted once, when it is recorded (core#1569).** The fence recorders wrote a refused
  tool call's command (and the reason that quotes it) to the decisions log raw, so an inline token or a password in
  a URL reached storage even where a reader later showed a redacted copy. The estate fence (both arms), the
  filesystem boundary (both arms), the remote-write fence, the phase scope, the infra recorder (the hook relay's
  fallback) and the MCP REST-boundary recorder now pass that text through the tool-activity redactor before the
  record is written (`seat_text`), and so does every `wicked-governance: DENY (…)` diagnostic that quotes a
  refusal's reason (the infrastructure-cause prints went through `seat_text` only with core#1577).
  The fold, the events and the gate prompts read only that copy. The redactor is the same one the wire uses, so a
  `-u` / `-p` value is cut in the stored command too (`git push -u ***`, `mkdir -p ***`; the boundary reason still
  names the resolved path).
- **A power run no longer pauses because its change spans crates of one repository (core#1572).** The power
  checkpoint read the review-scale `products` signal (each `crates/<x>` / `packages/<x>`, else the root) as its
  spread, so a one-issue fix across crates rescored higher and paused at `pre_handoff` with "the change spread into
  another product" (rig runs 97ee72d4 and 40f41c9c). Two concerns now have two numbers. Rigor keeps `products`
  exactly as before: review depth, QE and phase minimums still escalate for a cross-crate change. The spread is
  `repositories` (one for a run's own repository), so only a change that adds a repository pauses. Rigor growth inside
  the repository, even two bands at once, is no longer a power pause: the checkpoint raises rigor and the plan gains
  the phases the band requires (the escalation is its `rigorRescored` row); a rise into the high-risk band is still the
  plan gate's approval, as before. The intake no
  longer seeds the spread baseline from `products`, and the turn-start rigor the two-band check read is gone.
  The checkpoint also skips untracked scratch, as delivery does: an untracked file under `tmp/`, `.cache/`,
  `test-results/` and the other delivery scratch and tool-output directories, at any depth, is not part of the change
  it scores, names git would quote included (core#1573; run 40f41c9c's extra "product" was a CLI's task output
  under `tmp/`).
- **A chat or run bound to a project graph can read it (crew#1497).** The grant recognised only the repo-graph
  shape. `<state home>/project-graphs/<id>/code-graph.db` is the store the engine vouches for and hands over as
  `WICKED_ESTATE_DB`, but it got no read root and no seat-container mount. The seat got no answers from it, and
  project chats fell back to grep. That directory is now granted READ only: exactly the bound project's directory,
  real directories and file only (no link on the grant), under this daemon's state home only. It never gets a
  write root, so a seat can change nothing there (no link swap, no forged crew manifest, no planted temp file).
  Reading it needs wicked-estate 0.35.7, whose `--readonly` server opens the graph read-only, and crew leaving the
  graph in DELETE journal mode. The repo-graph grant is unchanged.
- **A seat's commit keeps a git name that ends in a Unicode space (core#1565).** The identity read from `git var`
  trimmed every trailing Unicode space, so `Operator` followed by a no-break space became `Operator`, unlike the
  operator's own `git commit`. Only the one ASCII space `git var` prints before `<` is removed now.
- **A run whose repository has no git identity says so on the run and at its gates (core#1566).** With no identity
  configured, a seat's commits are refused (core#1485), but the reason reached only the daemon's stderr. The launch now
  reads the identity beside the minted worktree: off the actor on the interactive path, and beside the worktree add on
  the campaign path. It uses the seat's own rule (`usable_git_ident`). A missing author or committer emits a new
  `CoreEvent::GitIdentityMissing`, JSON `{type: "gitIdentityMissing", session, roles, remedy}` (camelCase like every
  CoreEvent type; additive, so a consumer that skips unknown types is unaffected). Every denial gate of that run adds a
  sentence (the seats' commits are refused until one is configured, with the `git config` commands to run) from the
  LATEST identity read of its worktree: every read (the launch's and each seat spawn's) replaces the record, so once
  an identity is configured and a retry's seat reads it, later gates say nothing. No git call at the gate.
- **A tool call the engine refused before it ran no longer withholds the operator's judgment over a failed floor
  (core#1562).** At a repo-checks floor gate (a known-red base among them) any other denial withheld "Approve as your
  own judgment", including the estate command fence's refusal of a graph write that never ran (run 5cfb1a2d: a
  manual `wicked-estate index`). Every remaining answer re-ran the same failing floor. The gate fold now folds the
  step's decisions log a second time with those refusals discounted. Only when that pass is clean (no policy deny,
  no corrupted line, the hook-fired proof present, no write the write-root witness caught) does it mark the denial
  `refused_before_run`, listing each refused call: evaluator, rule, tool and the command, which is redacted and
  capped at 2,048 bytes (cut at a character boundary, never inside a redaction marker). It is still a denial
  (retries, floor re-runs and the carry are unchanged); the operator's judgment is offered over it, and the prompt
  names every refused call and what the seat tried (with more than five, each quote is capped at 300 characters). When the judgment is withheld, the prompt now says
  so and names each layer that withholds it. A reviewer turn's standing denial is never masked by the executor's
  refused-only one.
- **napi-release drafts the GitHub Release for each core-ts tag; the operator publishes it after certification
  (core#1552).** npm got every core-ts version, but nothing made a GitHub Release, so the Releases page's Latest
  stayed a hand-made 0.7.29. A new `registry` job waits until npm serves all six packages at the tag's version (the
  wait the lockfile job had, moved so both follow-ups share it; `lockfile` now `needs: registry`). After it, a
  `github-release` job (`contents: write` on that job only) creates the tag's Release as a DRAFT with the version's
  CHANGELOG block as notes. CI never publishes the draft and never sets Latest: the operator/coord publishes it and
  sets Latest after JOURNEY CERTIFIED. An existing Release for the tag, draft or published, is left alone, so a re-run
  never errors. `scripts/changelog-section.py` reads both the `- **core-ts X.Y.Z**` bullet and the older
  `## [core-ts X.Y.Z]` heading (also the combined `## [0.4.0] / [core-ts 0.4.1]`), drops link refs and scrubs home
  paths; exit 1 (no block) drafts a generic note, any other failure fails the job. Its tests run on CI's Linux leg.
  Earlier versions are not backfilled. A full re-run after a publish still fails at npm (core#1556).
- **A seat's commits carry the operator's git identity, whatever the seat configures (core#1485).** Every seat
  spawn now also sets `GIT_AUTHOR_NAME`/`GIT_AUTHOR_EMAIL` to the author and `GIT_COMMITTER_NAME`/`GIT_COMMITTER_EMAIL`
  to the committer the operator's own `git commit` in the seat's worktree would record, each asked of git
  (`git var GIT_AUTHOR_IDENT` / `GIT_COMMITTER_IDENT` in the daemon's environment from that worktree), so git's own
  precedence applies: inherited `GIT_AUTHOR_*`/`GIT_COMMITTER_*`, then `author.*`/`committer.*`, then `user.*`, across
  system, global and repository config with their includes (an `includeIf "gitdir:…"` or a repository's own identity
  applies). git ranks this environment above every config source, so a seat that names itself with `git -c
  user.name=…` or in its replica's `.git/config`, or a pod whose copied config did not arrive, no longer authors
  commits as itself (wicked-studio#1151 was delivered with four `pi <pi@local>` commits). What git itself keeps
  possible stays: `--author` sets the author (the committer stays the operator's), and `commit --amend`/`rebase`/
  `cherry-pick` keep an existing commit's author. It reaches Kubernetes seat pods through the existing unit-env
  hand-off. A role with no configured identity (git's host-name guess does not count: `user.useConfigOnly`) gets an
  empty name, so the seat's commit is refused with git's "empty ident name" rather than landing as the seat's own
  identity, and the daemon logs which role is missing.
- **The engine owns the QE evidence dir, and a QE binding miss re-runs QE (core#1484, crew#1554).**
  Before the QE executor turn the engine creates the attempt's QE run in the run's ledger (complete
  project, scenario and run rows, `config.json` when absent, the `evidence/<uuid>` dir) and the
  directive names it (`accept --phase evidence --resume <dir>`); a same-tree retry resumes the last
  bound run, whose dir the engine now empties itself. The bind reads that dir, never a `QE-EVIDENCE:`
  line, so a hand-made dir with no run record, a non-UUID name (`run-471`), prose or a parent dir, and
  an earlier attempt's run no longer fail the bind. A missing `test-plan.md` is the reviewer's to
  judge (the reviewer brief says so), not a bind failure. On a power run, when a fresh QE run's
  evidence could not be bound and no reviewer ran, the hand-off answers the gate with `retry_qe`
  (no hand-off round spent, not booked as a review round) instead of sending the work back to the
  build; the redo's own checks still apply (its cap, QE still required, a free reviewer seat), and
  when they refuse, the gate stays open for the operator and the build is not rewound.
- **A reviewer's FAIL is never a worker error (core#1496).** An agent evaluator turn whose answer
  says `VERDICT: FAIL` is judged as that FAIL even when the runner marked the turn failed or a
  tripwire would have failed it over, so no other seat is asked in its place (the classifier's
  substring match had read "tests all exited 0" in a FAIL's own text as a crash, run 4ff99f51). A
  failed turn's PASS is not promoted: it may have been cut off or echoed, and it still fails over.
  A seat-credential refusal never erases a FAIL either: the refusal is appended after the
  reviewer's answer (so the gate's bounded findings, the answer's tail, always carry it) and the
  FAIL stays the result (delivery still scans the work before any push).
  Every escalation and adjudication gate, and the def gate that reviews a unit, says which seats
  gave no verdict first and which seat's result it shows (or that none produced one).
- **Uncommitted build output in a written-back root no longer fails the run (core#1498).** The
  Kubernetes write-back leaves out a directory holding a cache-directory tag (`CACHEDIR.TAG`, which
  cargo writes into every target dir whatever its name: `baseline-target/`, a CARGO_TARGET_DIR in a
  walkthroughs dir) instead of refusing the whole write-back (run ea75313b lost a QE PASS that way).
  Never the root, never inside git metadata, never a dir that holds a `.git` entry at any depth (a
  nested repository or a submodule), and never a dir whose name, compared folded, is or holds a
  path the tree's index tracks. The stream's budget only ever leaves out an untracked file of a git
  tree: tracked changes, plain roots (the QE evidence), bound files and repository-free trees are
  sized first and always come back, and when they cannot fit the write-back is refused, naming the
  largest, never a success without them. The host then checks every left-out path against its own
  file system, which no seat can change: a file left out for the limit outside a git tree, a
  left-out path holding a `.git` entry at any depth, or one holding a file tracked by the root's
  repository or by any repository rooted on the path (paths compared folded, so a re-cased or
  zero-width alias is found too) refuses the write-back and names it. What is left out is never written and never
  read as a deletion, and the step's output names each path. Build output a seat COMMITS still
  lands through its commits, as before. Seats already get a default CARGO_TARGET_DIR outside the
  worktree (`seat-build/<cli>/target`).
- **Power-mode notes reach every turn, and "no change" is a structured field (core#1486, core#1495).**
  A build attempt's retry or send-back notes (the operator's `amend` note of the latest round, the
  review findings it was sent back with) ride turn 1 as their own block and every later turn ahead of
  the task as authored, whose tail the continuation clips (the note `amend_unit` appends there was
  lost); a later retry with no new note restates none. The
  code-evidence floor's `NO CHANGE NEEDED` phrase search (19 negation cues) is replaced by a
  structured line, `NO-CHANGE: <why>`, like `VERDICT:` and `HANDOFF:`; the engine's own prompts and
  the orchestrator brief now ask for it. A power build keeps a `NO-CHANGE:` line any turn wrote
  through the fold that saves only the final turn's text (a later invalid field withdraws it), and a
  minimal declaration on an unchanged tree is not refused as too-short prose. Fenced examples, `>`
  quotes and unfilled `<placeholders>` never declare. The engine still compares the tree itself.
- **A steer queued for one unit is never delivered to another (ledger 2026-11-16 10:48Z).** An
  operator message queued while a unit executes belongs to that unit: its next turn or dispatch hears
  it; a unit dispatched after it does not (a QE steer reached the builder).
- **Invalid seat egress settings fail closed.** A non-Unicode `WICKED_SEAT_EGRESS_HOSTS` value
  now disables CONNECT egress and emits a warning naming the variable, instead of silently
  selecting open egress. Only an unset value selects the open default. Gemini telemetry and
  Codex discovery comments now distinguish restrictive lists from the open default.

### Changed

- **Seat egress is open by default (core#1476).** With `WICKED_SEAT_EGRESS_HOSTS` unset (or `*`, alone or
  inside a list) the gateway's CONNECT listener serves one `egress-allowlist` route with no `hostnames`
  key, so a seat fetches crates, npm and PyPI packages with no operator setting (agentgateway v1.6.0
  matches `hostnames: ["*"]` against nothing, so `*` is never rendered). An empty, whitespace-only or
  `none` value keeps today's no-route behaviour; any other value is exactly that comma-separated list.
  Seats still get no credential (an https push to github.com has none) and the seat NetworkPolicy is
  unchanged.

- **Seats get the Rust toolchain (core#1476, slice A).** A builder or QE seat on a Rust repository
  had no `cargo` (exit 127), and the checks floor could not build a repository whose
  `rust-toolchain.toml` names a toolchain the image lacks (wicked-estate's `channel = "stable"`:
  rustup tried to install it into a read-only `RUSTUP_HOME`). The checks floor image now links the
  pinned toolchain's binaries into `/usr/local/bin`, the floor's `PATH` drops rustup's proxies (a
  repository `rust-toolchain` file is not applied; the platform scope says so), and every seat image
  includes the checks recipe as a named stage, avoiding local-image pulls by BuildKit OCI workers
  (the standalone checks image is still ensured and rebuilt if removed; `WICKED_SEAT_BASE_IMAGE`
  still overrides). Each container seat unit gets a per-run, per-CLI `CARGO_TARGET_DIR` and
  `CARGO_HOME` under `<worker home>/seat-build/<cli>`, neither seeded from the host nor written
  back (fenced units keep per-unit `scratch/target`, removed at settle), so build artifacts no longer
  come back when `.gitignore` lacks `target/`. The cargo write-back regression runs a real build
  using the planned environment and replica mappings. New CI job
  `seat-toolchain` builds both images and runs cargo on a `channel = "stable"` crate with an
  executable `/tmp` tmpfs so `cargo run` can execute the binary.

- **A `cd` on its own line no longer fails the unit that wrote its own root (run 8e0ffbec).** A Bash
  call such as `cd <plan dir>`, a line break, then `cat > chapters.json <<'EOF'` is still refused,
  because if that `cd` fails the heredoc lands in the shell's previous directory. The refusal is now
  advisory when putting `&&` in place of that one line break or `;` would pass, and it names that
  remedy, so the seat retries instead of the unit being denied. `cd <dir> && cat > f <<'EOF'` with its
  body now passes when the heredoc is plain data (`cat`/`tee`, a plain delimiter, nothing expanded).

- **The Bash write scan sees a command after a line break or a glued operator (wicked-core#1465).**
  `true` + line break + `tee /outside/f`, and `cd x&&cd -&&sed -i … f`, are judged as separate
  commands. Heredoc lines and commands holding `${` keep the old reading. A write after more
  directory changes than the scan follows (64) is refused.

- **Corroboration counts converted documents as docs.** Estate now indexes PDF, Word, PowerPoint, Excel,
  OpenDocument, RTF and EPUB files as the Markdown it converts them to, so `is_doc_path` lists their
  extensions: a requirement named in a `.pdf` or `.docx` counts that file as a doc mention, and those
  extensions are no longer taken for code extensions when looking for unindexed source files.

- **Kubernetes seat commits carry the operator's configured git identity again (wicked-core#1456).** The
  operator's `user.name` and `user.email` from the seat-owned git config reach the seat pod, so
  k8s seat commits carry that identity again. Other global settings are not carried.

- **The Kubernetes checks floor copies each side with its own `.git` (wicked-core#1453).** HEAD
  names the side, `origin/<default>` names the run base, and no other history is copied.
  Repository tests can use `git ls-files`, `git merge-base` and `git diff <base>` on the floor.
  The private `.git` is best effort: a failed build is logged and the tree is copied without it.

- **Rancher Desktop's containerd images are visible to Kubernetes (wicked-core#1449).** The k8s runner now
  builds and inspects images with `nerdctl --namespace k8s.io`, the store the kubelet reads.

- **The requirements read carries a confidence-weighted headline, `coverage.weightedPct` (core#1445).** The header
  counted every resolved behaviour as a full 1 (86% shown against 41% strictly true on a measured slice).
  `weightedPct` is `round(100 × Σ w / denominator)` over the same behaviour-bearing denominator: a human-validated
  requirement weighs 1.0, a business rule its confidence (at most 1.0), a resolved node with no numeric confidence the
  resolve threshold, and risk-flagged and unaccounted nodes 0. Each weight is fixed-point, rounded to 1/10,000
  (`round(10,000 × c)`), and the sum is in integers, so one graph always gives one percent. It is optional on the wire
  and computed at the read, so older readers still parse and the persisted label is unchanged. `real_pct`,
  `meets_minimum` and the coverage gate are unchanged.

- **A Stop no longer holds the engine while its worktree is deleted (wicked-core#1429).** On the dev daemon one gate
  answer took 175 s: a Stop cancels the run, and the cancel reaped the run's worktree on the engine's single actor
  thread, deleting its `node_modules` file by file while every other run's reads, gate answers and step results
  waited. The reap now runs on its own thread. The cancel waits at most 500 ms for it: a quick reap's
  `worktreeRetained` is still said before `runCancelled`, and a slower one says it when it ends. A relaunch of the
  same run id waits its turn on the tree, so it never adopts a tree being deleted. The load harness
  (`tests/load_actor.rs`, `WICKED_LOAD_GATES=1`) now answers gates at N runs, including Stops over trees with a
  3,000-file dependency directory, and asserts no actor command takes a second. Crew's stall-watchdog list already
  reads the off-actor read model (#1407); its timeouts during the stall were the binding's worker pool waiting behind
  blocked calls (crew#1495).

- **The boot reaper removes only worktrees its own daemon minted (wicked-core#1373).** Two daemons on one host (a
  stable daemon and a test rig, each with its own state home) can register the same checkout. Restarting either one
  force-removed the other's live, parked and retained worktrees, uncommitted work included, because a run id its own
  store did not know was treated as an orphan (the self-test's S12 saw 5 of 5 removed). Every worktree a daemon mints
  or adopts now carries that daemon's id in its git admin dir (`.git/worktrees/<name>/wicked-daemon`, a digest of the
  daemon's store, with no path in it), beside the existing run-id marker. The boot reaper force-removes a tree of an
  unknown run only when the marker is its own. It never touches a tree marked by another daemon, not even that tree's
  check scratch. A tree with no daemon marker (another daemon's, or one minted before this release) is kept and
  reported, so an unknown run id alone never removes one. Terminal runs of the daemon's own store are still reaped
  only when clean. A daemon never reuses, cancels away or reaps a tree another daemon marked. Unknown-run trees
  minted before this release stay until a resume marks them or they are removed by hand.

- **A governance pack's rules apply only where the pack's scope fits the run (wicked-core#1414).** The mcp-server
  pack's MCPS-1001..1007 were judged on every run with a build or review step, so a crew change that builds no MCP
  server was ruled broken on MCPS-1007 (an SPDX header on every file) and the operator had to skip it. Each shipped
  pack now has a scope in the engine's pack table. The mcp-server pack fits a run launched from the `mcp-server`
  preset, or a change in a codebase that builds an MCP server: a manifest at the worktree root or above a changed
  file depends on an MCP server SDK, or an added line imports one. When the pack does not fit, by fact, its rules are
  left out of the run's rule set before the check, so they are never judged or skipped, and the rule check's note
  names them. An unknown fact removes nothing (the run's session or a manifest cannot be read), and an
  operator-edited pack rule is still judged. `review-loop` and `stack-builtins` fit every run.

- **POL-2101 no longer breaks on a missing record line when the check was made (wicked-core#1381).** The
  stack-builtins rule was disputed or broken on nearly every governed run because the builder's output had no
  stack-check sentence, even when the rule judge found no duplicated built-in. Three changes. A code-writing agent
  unit's prompt now asks for one line, `STACK-CHECK: looked at <docs or source> :: offers <what it provides for this
  job, or nothing this change needs>` (the governed-worker skill asks for the same line). The rule's record call is
  also shown the reviewer's own output at the gate, and the record clause is kept when every code-writing step's
  record states the check or the reviewer's record does. A KEPT must quote one of them. A BROKEN must name a creator
  record shown whole, and it counts only when the reviewer's record was shown whole too. The substance half is
  unchanged, so a duplicated built-in still breaks the rule (deny-dominates), and so does a code step that left no
  record at all. The rule is now NOT_APPLICABLE by fact on a change that touches only prose (markdown, reStructuredText, a
  license, readme or changelog) or images (a `.txt` or a lockfile still reaches the judges), and the
  substance judge is told that a text, literal, prompt or comment-only edit is N/A while a change to logic is always
  judged. The rule statement is unchanged, so stores seeded before this keep the record split. The pack doc gains a
  "when it does not apply" paragraph.

- **Requirements carry a business domain, not just their directory (reqgraph Fix B).** A requirement's domain is
  its package directory (`<dir>::REQ-NNN`), which fit a product owner's view on 57% of the rows measured on AutoGPT.
  wicked-garden's extractor now proposes the repository's business domains from code evidence and writes each rule's
  pick on its code node as a `business_domain` annotation. `domain-graph` reads it: each requirement carries an
  optional `business_domain` `{id, name, confidence}` (the highest-confidence pick that parses; anything malformed is
  ignored, never repaired), and `metadata.business_domains[]` lists each area with its purpose, its requirement count
  and the package directories it spans, which maps the unchanged requirement keys to the business area. Keys,
  `SatisfiedBy` edges, overrides and coverage do not move: the annotation is not an accounting type. Domain-model
  documents stay `1.1.0` (both fields optional, 1.1.0 only); the schema bundle is 1.3.1. The page review also judges
  the proposed domains and the picks.
- **domain-graph no longer warns about its own nodes (wicked-core#1376).** The coverage classifier's
  unknown-kind warning skipped nothing, so every build printed it twice for `requirements_target`, the node that
  holds a repository's own minimum. Core's own kinds (`requirements_target`, `requirements_graph`, `domain`,
  `requirement`) are now known and skipped; any other unknown kind still warns.

- **The requirements share counts only real behaviour (wicked-core#1375, #1235).** A requirements-graph measurement on
  AutoGPT's backend found about 30% of the units the share counted were not behaviour: stub bodies, empty and
  field-only classes, constructors that only store their arguments, and test helpers in `billing_e2e/`. Estate
  (≥0.35.2) now records the body shape on each function, method, constructor, class and struct it inspects
  (`metadata.behaviour`: `real`, `stub`, `data` or `test_support`). The share leaves `stub` and `data` units out of the
  denominator as structural, and `test_support` units (Rust `#[cfg(test)]` modules and `#[test]` functions in product
  files included) as not product. An absent, `real` or unknown value still counts. The test-directory rule changes on
  every graph, with or without the key: it now also matches named kinds of test (`integration_tests/`, `unit-tests/`,
  `load_test/`) and test-helper segments (`test_utils/`), and a `*_e2e/` directory when most code files directly in it
  are tests by name (AutoGPT's `executor/billing_e2e/`). An arbitrary `*_tests/` or `*_e2e/` (`ab_tests/`,
  `crypto_e2e/`) stays product. On the AutoGPT slice (the measured map's graph) the share moves from 66% (765/1,158) to
  71%. No wire change: `behavior_bearing` shrinks and `not_product` grows by the test-support count.
- **A unit's dispatch reads its worktree off the actor, once (wicked-core#1390, part 2).** A dispatch used to take up
  to four git snapshots of the run's worktree on the actor thread (the baseline, the tree a new author starts on, the
  QE floor note's tree, the editor-conformance tree), plus an Apps publish's and a walkthrough's tree reads, a QE
  unit's diff score and a reviewer's requirements record (the code graph and git history). Each snapshot re-hashes
  every tracked file; on the dev host one took 30–45 s for a 1,300-file worktree, and every read and gate answer of
  every run waited behind it. Now the dispatch decides those reads on the actor, persisting nothing, and hands them to
  a probe thread. The thread takes ONE snapshot, which serves every use (no worker of the run is live in between, and
  a tree id is the content's), scores and reads on it, and posts `DispatchProbed`. The actor then runs the dispatch for
  real with the probe in hand. The probe is bound to the run's status, cursor, attempt and unit and to the worktree and
  repository registration it read. It is dropped when the run moved on (cancelled once persisted, failed, finished,
  relaunched, superseded by a newer dispatch), and read again when its inputs changed; the dispatch guard is checked
  again (a plan held meanwhile waits for its release). A probe that panics answers with no tree, so a guarded gate
  fails closed. After a step, the worker (in-process, bus-mediated, and a Tool's thread) reads whether the worktree is
  clean, a failed attempt's tree and a pre-build unit's phase-scope observation, so the fold no longer runs those on
  the actor. Other synchronous actor work that remains (pinned validators, graph reads at plan scope) is
  wicked-core#1418.

- **Run reads no longer wait behind the engine's single-writer actor; the actor's slow commands are named (wicked-core#1390,
  part 1).** `sessions`, `sessions_detail` (crew's GET /runs and the stall watchdog's `listExecuting`) and `run_team`
  are answered on the caller's thread from a read-only SQLite connection, each inside
  one read transaction. Before, a ~30 ms read queued behind one long actor command: on the dev host a worktree snapshot
  held the actor for 30–45 s, so GET /runs had a p99 of 35 s and the watchdog timed out 33 times. A read first waits
  (up to 100 ms) for a moment between two actor commands and pins its snapshot there, so a read issued after a
  command's event sees that whole command. Only when the actor stays busy past that budget does it read the last
  committed state. No decision reads it: gates, reassigns, delivery and every deny are still decided on the actor,
  which re-validates any answer sent on a read (a guard test pins which `Core` methods may use it). An in-memory or
  `postgres://` store, `WICKED_READ_MODEL=off`, a read error, or an actor that has taken `Shutdown`, keeps the read
  on the actor (so a stopped core's reads still fail as before). The actor now times every command
  by variant, logs any at or past `WICKED_ACTOR_SLOW_MS` (default 1000) as `wicked-core: slow actor command <Variant>
  took <ms> ms (backlog <n>)`, and `Core::actor_stats` (napi `actorStats()`, synchronous, never queued) reports the
  command running now and for how long, the backlog, and p50/p99/max per variant. `tests/load_actor.rs` (`#[ignore]`)
  is the load harness: N concurrent fake-seat runs on an M-file repo, measuring the run reads, an actor round trip
  and the real gate hook.

- **The checks floor can build an allowlisted native addon (wicked-core#1393).** The floor installs with scripts
  off (`npm ci --ignore-scripts`), so `better-sqlite3` had no binding, and wicked-interactive's bus and SSE tests
  failed or hung for an environment reason. A repository can now declare `"native_rebuild": ["better-sqlite3"]` in
  `.wicked/checks.json`. Each name must be on the engine's allowlist (`NATIVE_REBUILD_ALLOW`, currently
  `better-sqlite3`). Any other name, a non-npm install, or a missing package.json is a detection error on every
  checkout.
  - The install is unchanged. A new provisioning check, `native-build`, runs right after it. It calls the
    node-gyp that ships with the floor's own npm directly (`configure` then `build`), against the floor's own
    node headers. Nothing is downloaded, and no npm lifecycle runs, so no `.npmrc`, no root or package scripts,
    and no `.bin` shims. The check fails unless a `build/Release/*.node` was built.
  - The check runs where the repository's checks already run. In the container floor that is the offline
    checks container, building onto a private tmpfs over the addon's `build/`. The shared, read-only
    `node_modules` cache stays unbuilt. Its fill only creates the empty `build/` mount point, and the names
    join its key.
  - Like `install`, `native-build` is never compared with the base and never reused from a journal. The base
    runs its own `native-build` after its install.
  - Verified in the checks-floor image, offline and as uid 1000, with the cache read-only: the binding built
    in 44 s and loaded.

- **The checks floor and seat images run Node 24 (pinned 24.22.2), up from 22.** crew's SQLite uploads need
  Node 24.12 or 25.1 or later, so nine crew tests always failed in the floor, on the base and the change alike.
  The checks image, the seat image and the seat builder's default base now pin one Node release. A test asserts
  that this release meets crew's uploads requirement and every product repo's `engines.node`. Image tags are
  content hashes, so each image is rebuilt once on first use.

- **Fixed: "Re-run with the targeted tests" no longer turns into "run no tests" (wicked-core#1392).** On a repo
  with no targeted test command, the `targeted` answer at a timed-out floor's gate used to waive the whole test set,
  and the floor then passed and the gate allowed the change with no test evidence. Now a timed-out floor's report
  names what a targeted re-run would run (`targeted_test`, read before the first check runs). The gate refuses
  `targeted` when there is none, and stays open with the alternatives named. The timeout's denial text says
  either "re-run with the targeted tests (`<source>`)" or that no targeted re-run is offered. A targeted re-run that
  still finds no targeted command fails closed (the floor reports `not_run` and denies); it never waives the tests.
  `accept_partial` remains the explicit waiver. Its floor note now leads with "tests waived by the operator
  (`accept_partial`): …", and the gate receipt records `skipped[] {instrument: repo_checks, reason:
  waived_by_operator}`, which the delivery receipt carries.

- **The checks floor image and the seat images carry Python's test toolchain (wicked-core#1401).** wicked-garden's
  suite runs `python3 -m pytest`, and neither image had pytest, so every garden run's floor failed with "No Python
  with pytest found" and the operator had to approve the gate as their own judgment. Both images now install
  `python3-pytest`, `python3-yaml` and `python3-zstandard` (the checks image also gets `jq`, which the seat image
  already had; the seat image also gets `python3-venv`) from the Debian
  archive the images already use: no PyPI, no installer script, no new registry. Image tags are content hashes, so
  each image is rebuilt once on first use.

- **Seat networks take a /26 from a wicked-owned pool instead of a whole default address pool (wicked-core#1377
  follow-up).** Docker's default address pools hold about 31 networks, and each seat network took one, so a host
  capped out at about three concurrent runs. Each seat network is now created with an explicit subnet from
  `WICKED_SEAT_SUBNET_POOL` (default `10.213.0.0/16`), cut into `WICKED_SEAT_SUBNET_PREFIX`-sized slots (default
  `/26`, 24..=28 allowed): 1024 seat networks. A slot is free when it overlaps no subnet of the runtime's networks
  and no route on the host, so a VPN or corporate route is never shadowed. Routes come from macOS `netstat -rn`, or
  on Linux from `ip -4 route show table all` (every table). Routes that cannot be read in full refuse the
  allocation. The runtime's networks are read from their inspection JSON (docker, podman and nerdctl alike). Engines choose and create under a host-wide lock (`/tmp/wicked-seat-subnet.lock`, created
  shareable by every user),
  so two daemons never take the same slot. A slot the runtime still refuses as overlapping moves to the next, up to
  8, then once more on a fresh listing. A pool with no free slot is `address_pools_exhausted` naming the pool. The
  slot is released when the network is removed (the reap or the sweep). `WICKED_SEAT_SUBNET_POOL=runtime` keeps
  the runtime's own pools. A malformed, empty or non-Unicode pool or prefix, or a pool wider than a /12, is refused,
  never
  silently replaced. Gateway external bridges keep the runtime's pools (one per daemon).

- **A skip's judge-only re-run no longer re-judges the process rules; a disputed rule that no council can take says why
  and names who could sit (wicked-core#1378, wicked-core#1379).** A `skip_rules` / re-check answer never ran the
  reviewed seat again (the re-judge carries its output, at every step); what it re-judged was the four process rules,
  whose evidence is the engine's record of the step, and that record named the re-run's own attempt number, so every
  re-run moved their evidence key with nothing else changed. On a judge-only re-run the record now names the reviewed
  attempt, so those rows come back from the cache. Process rules never hold a gate, so this cannot pass a held rule.
  POL-2101's combined row now records `recordUnsettled` (the status of its record part) when that part, judged apart
  from the change, is what keeps the row from a council: the hold reads `record_unsettled: the rule's record part (the
  step records) is broken, and a rule council is shown only the change, so no council can rule on it`, no longer the
  false "the rule judge saw only part of the change". A council too short of seats now says who could sit and who the
  parties are, both where the worker finds fewer than three seats distinct from every party and where the council finds
  fewer than three voters on the run's unbenched roster (`seats_benched: 1 eligible seat(s) (pi), a rule council needs
  3; the parties: claude built the work; codex judged the rule and reviewed the step`), and records those seats in
  `council.eligible`. Who may sit, the council size, the evidence bar and deny-dominates are unchanged: a disputed rule
  still holds until a council rules or the person skips it with a reason.


- **Docker running out of address pools now says so, and the engine sweeps the networks it leaks (wicked-core#1377,
  wicked-core#1356 item 2).** A seat network create that failed was always reported as `container_runtime_down`
  ("`<runtime> version` failed"), even while the runtime answered. The pilot then waited out host load for about 90
  minutes while Docker had run out of address pools. The floor now classifies the failure. Docker's "all predefined
  address pools have been fully subnetted", or podman's or nerdctl's "find free subnet", is the new
  `address_pools_exhausted`, and its remedy is to list the networks and remove the unused ones. An error saying the
  CLI could not reach the engine is still `container_runtime_down`, and so is any other error when a fresh liveness
  probe finds the runtime down. Everything else is the new `seat_network_unavailable`, which also covers the
  gateway's external bridge, carrying the runtime's own error. The actor routes both new kinds as an infrastructure
  fault: a `failure` gate that names the network, its cause and the fix (address-pool advice only for pool
  exhaustion), with no bench, no failover and no runtime wait.
  The arming sweep now runs at the first arm and then at most once an hour, where it ran once per process. It prunes
  unused seat networks after 1 hour instead of 24. A gateway's external bridge is now created with a second label,
  `wicked.gateway.dir=<gateway dir>`. The sweep removes a bridge (`wicked-agw-<12 hex>-ext`), by its full network
  ID, only when all of these hold:
  - the bridge carries both labels;
  - the runtime lists it as dangling and no container is attached;
  - it is at least an hour old;
  - its labelled gateway directory hashes to the bridge's name and no longer exists on this host;
  - the runtime answers definitively that its gateway container does not exist.

  A daemon whose directory is gone cannot start a gateway, so the sweep never removes a bridge another daemon is
  about to use. A bridge made before the directory label existed is never removed. The gateway part is bounded to
  about 45 s, beside the two prune commands. A runtime that cannot list dangling networks (nerdctl) sweeps none of
  them. The engine adopts an existing bridge only when it carries the gateway label. A bridge create or inspection
  that could not reach the runtime is the runtime's outage, and every bridge refusal names the bridge and a
  redacted cause.
  Networks the engine did not create are never touched, including the leftover `onboarding-dependencies`,
  `docling`, `temporal` and `local` networks.

- **Indexes are bounded by a budget sized from the code, not a fixed bound (wicked-crew#1481).** New
  `index_budget`: `budget = max(120 s, files × 0.30 s) × 1.15`, where files is what `git ls-files --cached --others
  --exclude-standard` lists for the tree being indexed (a walk that skips `.git` when git cannot list it, so an unknown
  size never shrinks the budget). It replaces the fixed 120 s on a launch's base re-index (D8) and on the repo watcher's
  checkout re-index (`indexRepoGraph`), and bounds onboarding's first index, which had no bound: a Tool step whose argv
  is `wicked-estate index <tree> …` is killed past the tree's budget and FAILS (not a cancel), saying which budget it
  hit. A timeout now reads `the indexer exceeded its budget of 760s for 2203 files and was killed`. New napi
  `Core.indexBudget(tree)` → `{ trackedFiles, counted: "git" | "walk", budgetMs }`, so crew's project-graph refresh uses
  the same formula instead of its own fixed 600 s.

- **A repo's checkout can be re-indexed under the launch indexer's lock; a dirty-tree graph is not a run's base
  (wicked-core#1230, crew repo watcher).** New napi `indexRepoGraph(repoRef)` (`code_graph::index_checkout`): it runs
  the onboarding index step's own command, `wicked-estate index <checkout> --db <code_graph_db>`, into the repo's
  EXISTING graph while holding `BASE_INDEX_LOCK`, so crew's repo watcher is never a second writer beside a launch's D8
  base index. It is bounded at 120 s, answers `no-graph` for a repo onboarding never indexed, and answers `held` (with
  the run ids) without writing while a run on the repo is planning, distributing or executing, or is a domain mapping
  that has not ended, read under that lock,
  after the launch path persisted its Planning stub, so a launch whose D8 took the lock first is always seen. The daemon
  store is read-only and closed before the index runs. The state-home registry (`tests/fixtures/state-home-subtrees.json`)
  classifies crew's new `repo-watch.json` (and its `.tmp-*`), so the worker Read fence never refuses a launch over it. `review_scale::graph_age` now also reads estate's `repo_info.dirty`:
  a graph recorded at the base commit but not known to be the base is `Dirty`, not `Current`. That covers a working
  tree with uncommitted changes, every checkout re-index (a live checkout is never an immutable base, so its graph is
  marked dirty after the index), and an index that did not finish (estate records the new commit before it rewrites the
  rows; both writers now mark the graph dirty on a failed or killed index). So a launch's D8 re-indexes such a graph
  from the run worktree instead of trusting it, and a parked run's floor finds it not at its base and runs the declared
  suite, the reason disclosed. Domain mapping pages still read the graph
  with no base check (#1230 stays open); crew's watcher does not re-index a repo while a `domain-extraction` run on it
  is live.

- **A broken warning can be skipped with a reason (e2e-1105 CJ9).** A `/plugin` job started from words, with no
  issue, delivered its pull request and then held at the deliver step: the rule `learn-linked-issue` (severity warn,
  "Every pull request names the issue it closes") was judged broken, and the gate refused `skip_rules` on any broken
  row, so the only ways on were a rework that could not add an issue or stopping the run. A broken row of a rule with
  severity `warn` or `info` (not a process rule) now carries `waivable: true` on the receipt, re-derived on every
  check; the gate's `skip_rules` takes it with a written reason, and the row becomes `skipped`, labelled with the
  reason on the run, the gate and the delivery. The skip answers only that rule's content (its key carries the
  severity) and evidence. A broken `error` or `critical` rule is still reworked, and the escalation prompt names the
  waivable rules and the skip.
- **A claude unit reads the web only through the job's web source (e2e-1105 CJ3/CJ12).** A Research job picked the
  web, but its gather ran on claude, which used its own WebSearch and WebFetch: every fetch was refused in the seat
  container ("Unable to verify if domain … is safe to fetch"), the job's web source got no call, and the report
  stopped with no URL. Every claude unit launch now denies `WebSearch` and `WebFetch` on both carriers (the
  `--disallowedTools` argv and the settings file's `permissions.deny`), on every unit, not only one with a picked
  source: core does not hold the pick, and a unit without the web picked has no sanctioned web read. Chat sessions
  and council ballots are not units and are unchanged. The sourced report's gather and check directives now name
  how to reach the source: list the tools with the garden MCP shim, then call `mcp:web/search` and `mcp:web/fetch`. The
  learn workflow's research step reads the web source first too, and falls back to a seat's own web tools or curl only
  when the source is not listed (a claude unit has none now).

- **Fixed: a review-change reviewer's "reject" is its result, not a failed step (CJ13).** The `review-change` preset's
  review step closes with a `RECOMMENDATION:` line (approve, approve with conditions, reject) and its `VERDICT:` judges
  the review itself (complete, every finding holds at file:line), whatever it recommends; the semantic check passes a
  well-founded reject. A correct reject no longer holds the run at an escalation before the semantic check and judge.

- **The engine records which skills each seat uses (operator ask: learn which skills can be turned off).** Every
  wrapped adapter (claude, codex, pi, opencode, agy) reads its seat's tool calls for skill use before the live frames'
  rate limit and 160-character clip, and emits one `skillUsed` frame per unit attempt, signal and skill or script
  (bus `wicked.run.skill.<signal>`):
  - `directed`: the directive named it (`via` `phase`, `base`, or `qe` when QE acceptance is required);
  - `opened`: the seat loaded it: Claude's Skill tool with its delivered `wicked-garden:<dir>` identity, opencode's
    skill tool with a delivered name, or a successful read of a file inside a skill directory that launch was handed
    (the snapshot, codex's populated `CODEX_HOME/skills`). A worktree's own `skills/`, a listing, a glob, `test`,
    `echo` or a comment never counts;
  - `browsed`: one shell command named files from more than three skills (each is browsed, not used);
  - `ran`: the delivered launcher ran a script the snapshot has (`wicked-garden run scripts/<rel>`), or an
    interpreter ran one. Core names the script; crew credits it to a skill.
  - Names only: frontmatter names and `scripts/<rel>`, never a host path, argument or content. Copilot's text stream
    shows nothing; opencode and agy are read only on the container floor (their structured streams), not on the
    host floor.
  - Wire: new frame `skillUsed {session, ord, attempt, cli, signal, skill, via, how, script, gen, source}`;
    `skillsSnapshotHanded` gains `lever` and `skills` (the names that lever delivered; not mirrored to the bus).

- Run plugins use install-ledger topic grants with deny dominance, require conformance cases r0-r5, and follow a phase plugin branch in the editor-plugin preset.

- **A codex seat finds the bare `wicked-garden` launcher.** A codex seat is handed `<snapshot>/scripts` at the front of
  `PATH`, but codex (0.162) runs the model's commands in a login shell by default, and the seat image's `/etc/profile`
  sets `PATH` for a non-root user to a fixed list. So a bare `wicked-garden run …` failed with "command not found" in
  codex chats (graph grounding said the launcher was missing), while claude and pi seats ran it. Every codex launch now
  carries `-c allow_login_shell=false`, applied after the no-code posture so a read-only unit keeps it too. codex then
  also stops offering the model a login shell. Its commands inherit the seat's environment, as claude's and pi's do.

- **A skip at a re-check lands, and a review judge rules on the change (e2e-1105 F38).**
  - **The skip.** On run 672b5c14's `domain_coverage` gate, "Confirm or skip DEV-TINYMATH-1" re-ran the judge and the
    rule came back unchecked. A re-check is a re-judge: the seat does not run, and the floor is not re-run (its last
    result on the same tree stands, core#544). But the rule check keyed every row on the floor result it was handed,
    and the re-judge handed it none, so the evidence key moved and the person's skip, given on the same tree,
    answered no row. The rule check now reuses the unit's last floor result when it was taken on this very tree
    (equal snapshot tree ids). A critique gate, which has no floor, was never affected.
  - **The judge.** The review judge's prompt said to answer UNKNOWN whenever the evidence cannot show a rule kept,
    so the judges held a JSDoc rule about the repository's existing exports on a mapping run that changed only its
    own JSON files. A review judge now rules on THIS change (`rule_check::CHANGE_SCOPE_RULE`):
    - a rule about code the change does not add, modify, delete or call into is N/A;
    - a break the code already had is N/A (pre-existing);
    - UNKNOWN is kept for a rule the change does touch.

    wicked-core#1347 had changed only the page reviewer's instructions (and garden's E7), not the judge's.

- **A mapping run never delivers (wicked-core#1338).** `domain-extraction` runs launched from a repository (crew's
  default, studio's Generate it wizard, a chat's `/` Map the domain) carried a deliver step, and the plan's `extract`
  step (`produce`) counts as a creator, so the run ended with a **Deliver** it could not pass. There was nothing to
  push, the deliver floor ran the repository's own checks (red on the defects the map records as code mismatches),
  and a local repository has no origin. Only Stop ended the run. A plan whose only creator steps are the domain
  extractor's `produce` (`PlanSteps::maps_only`; DES-CATALOG-002 Q17) now takes no deliver step, neither from the
  launch nor from the band floor, so the run ends at its last step (the domain-graph approval). The run keeps the
  launch's deliver step, so a revision that adds a build step delivers as before.

- **A mapping page's reviewer judges the page, not the code it did not touch (wicked-core#1339).** A domain-extraction
  page review (run 92749083) was held as "disputed" on a JSDoc steering rule. The rule judge said N/A (the change held
  only the rules file), but the page reviewer called the rule BROKEN, citing the repository's existing functions.
  With two eligible seats no council could rule, so the person had to answer three gates. The page review's
  instructions (`RULES_REVIEW_INSTRUCTIONS`) now name the files a page writes (its worklist, rules file and apply
  report, and the coverage report). When the change holds only those, a break that the repository's existing code
  already had is `RULE <id>: N/A — pre-existing: …`, never an ITEM or a FAIL. A rule the page's own files break is
  judged as usual, and any other file the change touches is listed as a problem. Garden's governed-worker E7 says the
  same for every evaluator. The rule check itself is unchanged and deny-dominates: a reviewer's BROKEN against the
  judge's N/A still goes to a council, because the engine cannot tell from a cite whether a break predates the change.

- **The `run-cost` preset and the crew-tool channel (program CS6, core half).** "What would 40 bug fixes a month cost?"
  runs `facts` (`run`, a Tool: crew's fixed `wicked-crew insights-facts`, which prints crew's run facts: the window, the
  scope, what is left out, the population rules, every workflow group's wall time and spend percentiles, and the runs),
  then `model` (`understand`: the cost model from those facts only, the comparable group named as an assumption, the
  population stated, every number cited by fact id or formula), then `check` (`critique`, rubric `fidelity-to-source`,
  on a seat other than the model's, a FAIL held for a person). No creator, no deliver, no QE acceptance. Built-in list
  entry and descriptor ("Model run cost"). **Crew-tool channel:** a Tool unit is armed with its unit's capability token
  when it is an Apps run's (as before) or, in a `run-cost` run (`team_plan.preset`), exactly the `wicked-crew
  insights-facts` command; nothing else is (`actor::crew_tool_channel`). The crew half (the facts route and the
  command) is wicked-crew's.

- **The engine measures a draft's page count (program G12, engine half).** A draft with a page budget had no measured
  page count anywhere in its run: the review seat was told to print it, no seat has a browser, and the review stalled.
  The `interactive-draft` preset is now `draft → measure-pages → critique`: `measure-pages` is the new catalog Tool
  `draft_render` (stage test, neutral, auto; its catalog slot is right after `produce`, so a floor-added critique
  follows it). It reads the draft the creator declared (the launch's deliverable, opened beneath its declared root with
  no link followed), hashes those bytes, and runs garden's `page_count.py --render --json` on it in a new no-network jail
  (`validator::render_jail`: no loopback, no unix socket, writes only to its private temp dir), with the browser the
  daemon names in `WICKED_CHROME` (crew's managed `chrome-headless-shell`). The record (`WorkUnit.draft_render`:
  `outcome` measured/not_measured, `cause`, `reason`, `producer`, `file`, `sha256` of the raw bytes, `bytes`,
  `pages` only when measured, the structural `estimate`, `renderer`, `profile`, `counter`, `jail`, `attempt`) is a fact, never a gate: no renderer, no garden, no
  jail, a failed print or a draft that changed during the print are recorded as `not_measured` with their cause, and
  the run goes on. The critique is handed `[draft render record — unit N]` against the draft's sha256 now, and the
  rule never to render in the seat; an unmeasured or stale count makes a page-budget item DEFERRED, never a count.
  A send-back to the draft clears the record and re-measures; a re-plan keeps the step. Launch preflight exempts its
  exact command. The record is the contract for crew's publication floor (its reuse lands in crew): a `measured`
  record whose `sha256` and `profile` match the floor's own may stand in for a re-render.

- **Review and QE acceptance are handed the requirements a change touches (operator rulings 2026-11-06).** Every
  evaluator unit and the QE reviewer get an engine record, `[requirements this change touches — engine record]`,
  built on the host from the run repository's requirements map. It sits beside the work as evidence, never in the
  person's context block. It lists each requirement whose code (its `SatisfiedBy` link) is in a file the work changed
  (the dispatch snapshot's tree against the run's base, through the pinned git dir), up to 20 with "+N more", within
  4 KiB; map text is quoted as data. Each line has its statement, the code it names, and any
  known code mismatch ("code doesn't meet it: ..."). The record never presents the map as current: it says the
  requirements describe the code BEFORE this change, and a map built from any commit other than the run's base, or
  from an unrecorded one, is labelled STALE ("context to check against the code, never proof"). No map, nothing
  touched, or a failed read means no record; the record is never a gate. The QE reviewer keeps it, alongside the
  editor conformance record, and its brief says how to weigh it.

- **The `sourced-report` preset (program CS3, core half).** A read-only workflow behind the Research, Competitive,
  Due diligence, Analyze documents, Critique and Estimate cards: `gather` (team, `understand`) runs garden's learn skill
  in Report mode, starting with `report_check.py preflight` (a lens that needs documents stops when none are staged)
  and reading the web only through the job's web source (no web: it records `not-picked` or `unavailable` and goes on);
  `synthesize` (`understand`) writes the cited packet and runs `report_check.py check` on it through stdin (a
  read-only seat on a run with no repository has nowhere to write a file); `check`
  (`critique`, rubric `fidelity-to-source`, the learn skill's fidelity action) re-checks every claim at its source on
  a seat that neither gathered nor synthesized it, and a FAIL is held for a person. No creator, no Tool, no deliver,
  no QE acceptance. Built-in list entry and descriptor ("Sourced report"). The garden half is wicked-garden#1428.

- **Editor conformance requires cases 7 and 18 (program S9).** `CASES` grows from 12 to 14 ids to match garden's
  `CASES_V1` (wicked-garden#1424) and crew's `CONFORMANCE_CASES` (wicked-crew#1399): `7-edit` (the editor saves
  through its own UI: a visible control marked `data-wicked-save` makes exactly one version) after `6-forwarding`,
  and `18-shows` (it reads and shows the content it is handed, and re-reads on a new version) after `12-hash-pinned`.
  A report that did not run one of them is refused `cases_not_run`, naming it. The review's conformance record says
  `cases 0-12, 18` (`0-16, 18` for protocol 2), and the `editor-plugin` preset's build step names the save marker and
  its test step cites the new range.

- **The run's context block reaches every agent the run spawns (program context-block-core).** A person's own Goal,
  Approach and Constraints for a job, set whole by `Core::set_run_context` (napi `setRunContext`, capability
  `supportsRunContext()`), are kept on the session (`run_context`, so a restart keeps them), never drained, and put at
  the head of EVERY seat prompt the engine builds for the run: worker units of every role, power turns, team-step
  reviews, the gate judge, the rule judge (every rule-check call, the pack calls included), the delivery rule judge,
  rule and decision councils (in their topic), the QE reviewer, the floor fix, triage, the plan send-back and team
  member turns. Tool steps and the seat re-probe are exempt; the pty carrier refuses a unit carrying a block rather than
  drop it. The engine refuses (`bad_request:`, nothing stored, never clipped) any section its caller does not
  attribute to a person (`author.kind` must be `human`; crew attests the attribution from its trail), a section over
  1,500 characters, a block over 4,000 characters or over 15 KiB rendered (it must fit beside the largest judge
  prompt in one argv argument), a blank, unknown or duplicate section, and control characters or Unicode line
  separators other than LF and TAB; an older or equal `version` is a no-op answering the version in force,
  `sections: []` clears, an ended run is `conflict:`. A seat reads the block in force when its prompt is built (a set
  during a long launch still reaches it). The framing is the engine's: the block adds to the brief and does not
  answer, skip or change any gate, check, review or QE step, an evaluating seat reads it as stated requirements that
  can only add to what it checks, and every line of the person's text sits behind an engine mark (`│`) so a seat that
  echoes it never hands back a verdict, `RULE`, ballot, `STEP` or turn-end line. Every verdict still comes from the
  seat's own answer. A plan landing or a re-plan keeps a block set meanwhile.
  New events `runContextSet {session, version, sections, chars}` and `runContextDelivered {session, ord, version,
  recipientCli, recipient}` (one per seat handed it); the dispatched unit's `unitContextInjected` names
  `[context document v<n>]`. No event carries the text.

- **Requirements read: code mismatches, code age and the minimum in force (operator rulings 2026-11-06).** Each
  listed row's verdict carries `code_mismatch` (string or null): the extractor stated the requirement the code is
  meant to meet and found the code does not meet it. The row still counts as a real requirement; the mismatch is a
  finding beside it, read live from the store: the newest non-blank `code_mismatch` annotation, unless it is
  `"code meets it"`, which the extractor writes over an earlier mismatch when the unit is restated as met. A build records the commit its code graph was indexed at (`code_commit`), and
  `requirements_graph_for_repo` returns `code: { built_from: { commit, at, basis }, head, commits_behind }`,
  counted with git in the REGISTERED checkout (HEAD resolved once; `null`, never 0, for a commit that is not a
  hex object name, not held, not an ancestor of HEAD, in a shallow checkout, or when git does not answer within
  2 s), plus `target: { repo, daemon }`: the repository's own minimum (if set) and the daemon-wide one, read once
  with the minimum the coverage applies. `build` gains `code_commit`.
- **D8 no longer leaves a repository's graph rooted in a removed run worktree.** Indexing a run's worktree into the
  repository's graph recorded the worktree as the graph's root; once the run ended, freshness reads measured the
  graph against a directory that was gone (wicked-crew's graph reported files "deleted" that the checkout holds).
  The root is now put back to the registered checkout after the index. `wicked-apps-core` re-exports
  `GraphStoreMutExt`.
- **The coverage judge honours a lowered minimum (e2e F29).** After the person answered "Lower the minimum" (the
  repository's own target, 66% in run 1ec395da), the coverage step's deterministic floor passed, but its pinned
  judge rejected twice: the criterion it was given hard-coded "default 80%" and a no-store branch it cannot see, and
  a report written before the lowering still said "minimum 80%". The criterion now names no number: the minimum is
  the repository's own target when one is set, else the daemon's setting, recomputed by the engine from the run's
  store, and a share or minimum written in the work decides nothing (new validator pin `9a2c71609c3e3ced`; the
  script is unchanged and the pin re-seeds on every plan). The judge is also told the minimum the engine applies to
  this run, read from the repository's graph just before it judges ("held to 66%, the repository's own target"); with
  no graph it gets the same sentence without a number. A coverage denial now quotes the minimum the floor applied
  (the repository's target), not the daemon-wide one. Runs already parked keep the validator they were planned with.
- **A test file that is red on main no longer fails qe-author-tests' verify (e2e F30).** The verify step ran each
  produced test file and counted any non-zero exit, so tests added to a file that already fails on main failed the
  run. A produced file that fails is now run again on the run's base, and it is `class=pre-existing-on-base` (counted
  in a new `failed_on_base=` summary field, not against the run) only when all of these hold: the base is the commit
  the engine recorded for the run (`WICKED_RUN_BASE`, now handed to every generic Tool step; git replacement refs are
  ignored), the run changed no file other than tests, test fixtures and the plan, the base copy fails too, both runs
  print exactly one readable runner summary, and head has no more failing tests, more passing ones and no fewer
  tests in all than the base (cancelled node subtests, vitest unhandled errors, jest suite errors and playwright flaky
  tests count as failing; colour is off). Anything else, including a summary line printed twice (a test can print
  one), is the run's own failure, as before. The suite check excuses a shared failure only on readable counts with head no worse
  and no non-test change (it used to excuse on exit codes alone); without a recorded base it still derives one as
  before. The base runs see the head's installed dependencies (`node_modules`, `.venv`, up to the worktree root).
  The review step is told to fail a `pre-existing-on-base` file when any failing test is not failing on main or any
  added test fails. Known limits, covered by that review and the deliver floor: in one file, a new failing test plus
  a fixed main failure tie the counts; a test that prints a forged summary and then kills its runner before the real
  one is read as that forged summary.
- **A failed check parks instead of ending the run (e2e F30).** When a Tool step exits non-zero and the failure judge
  rules `fail`, the run now parks at the triage gate ("Unit N failed and triage escalated") instead of ending FAILED.
  For a check (a Test-stage Tool step such as verify), approve runs the check again, request changes sends the work
  back to the step that made it, reject stops. Any other Tool step (an install, a host step) is recorded as its
  command's failure, so request changes re-runs that command, never the creator (core#803). Agent steps and the
  deliver step are unchanged. No override of a failed check is added.

- **Redo the QE check when the isolated reviewer gave no verdict (e2e-1105 F23).** When the QE reviewer came back
  INCONCLUSIVE (it could not run its checks), no reviewer seat could run, or no verdict could be bound, the only
  clean way on was "approve as your own judgment", which turned an infrastructure miss into the person's verdict.
  Such a gate now takes a new action, `retry_qe`: the QE step takes its evidence again from the start (the last QE
  run is not resumed, so the earlier record is never re-bound) and a new isolated reviewer session judges it. A seat
  that gave no verdict on that tree is tried last within its tier (distinct, then executor seat, then reduced), and
  who may review is unchanged, so an author of the work never does unless the run is reduced assurance. A redo is
  never a verdict. No operator judgment is recorded, the run's QE decision stays required (the redone dispatch is not
  re-scored into a waiver on that tree), and only the new reviewer's bound PASS counts the step (deny-dominates). The
  redo binds a new QE run: the run it retired is refused if an executor names it again. The cap is 2 redos per QE
  step and tree (a redo on an unknown tree counts too); a new tree starts over. At the cap the gate prompt says so
  and the action is refused with the reason; with no reviewer seat to run on, the action is refused at the answer,
  naming why. The prompt leads with the redo and names what the reviewer could not run. The plain retry at a record
  that bound no verdict ("confirm to retry the phase") is unchanged and is not counted against the cap. Approve-as-your-own-judgment, `skip_qe`, request changes and reject are unchanged. Each redo is recorded on the
  unit (`qe_redos`: tree, attempt, outcome, the seats that gave no verdict, the reason, who, when). The napi door
  takes the token. crew's gate route and crew-api-types still need `retry_qe` before a client can send it.

- **A failing check in a package directory the change added is the change's own failure (e2e-1105 F24).** The base
  has nothing to compare there, so the floor used to class the failure "base red, cannot separate" and the gate card
  recommended the operator's floor override instead of Send back (W10 run 57bafff0, unit 7). The floor now reads the
  base COMMIT and the head's tree through the pinned git dir: when the base has nothing at the check's directory, the
  head has a directory there, and no base file was renamed into it, the base side says "the change introduced
  `<dir>`" and the failure is `new_failure`, its failing tests named as the change's. A renamed directory is not
  "added": base files moved into it (staged or not, edited or not, as git pairs them) keep the comparison unknown,
  the move named (rename detection runs with no limit; a skipped detection makes no claim). Nor is a directory
  the base reached through a link (`alias -> shared`, `alias/pkg`) that the change made real. A red base on a
  comparable directory is unchanged. The floor policy version moves to 14, so a recorded decision from before is
  not reused. The floor's other base-side exemptions ("the
  base declares no such check", `baseline_diff: false`) now match the engine's own wording at the start of the
  error, so a repository path quoted inside some other error cannot carry them.
- **The rule judge's answers are kept or explained, never read as silence (e2e-1105 F20, the judge half of F22).**
  An answer the engine does not count used to become "the judge did not answer for it, in its batch or asked
  alone". The row now says why, naming the seat: "the judge (pi) answered KEPT without citing a changed file by its
  whole path (its cite: ...)", "the judge (codex) was unsure: ...", no verdict block, no line for the rule, no cite,
  conflicting lines, a WAIVED that does not quote, a delivery KEPT that does not quote the pull request, or a cut
  diff. The judge's words are one line, capped at 300 characters. A review prompt now lists the changed files (up
  to 200, 8 KiB, fenced as untrusted data; a name with a control character is shown escaped, so its shown form never
  counts as a cite) and states the bar: a KEPT names a listed file by its whole path, and a line count, a directory
  or a bare file name does not count. The KEPT bar itself is unchanged. The asked-alone retry now tries the other
  eligible seats before the one whose answer did not count (or that timed out); with 9 rules on 2 seats it used to
  land on the same seat. Its prompt says which kind of miss it was, in the engine's words only. Deny-dominates: a miss
  that carried a BROKEN (conflicting lines with one BROKEN, or a BROKEN with no cite) is not asked again, so no other
  seat can answer it away; it holds for a person. Every miss stays unchecked (a hold), never KEPT. Cache keys are
  unchanged.

- **The rule judge reads the person's gate rulings (e2e-1105 F19, F1; operator decision Q1 = B).** A review's
  rule judge was told only the run's problem and its approved amendments, so a note at a gate ("learn-small-prs is
  waived for this plugin") reached the reviewer but never the judge, and a Retry with a note reused the cached
  BROKEN. The judge's instructions now start with the run's gate notes (Retry with a note, Send back, Land with a
  note; not a QE skip, a floor fix or an operator judgment), newest first, at review and at the deliver step. They
  have their own budget (2 KiB each, 6 KiB in all; a cut or an older ruling left out is marked), so the 8 KiB cut
  keeps the newest ruling and the start of the problem. Their header carries a digest of the whole ruling record, so
  a new or changed ruling, even past a cut, changes the evidence key and the rule is judged again. The engine's
  labels are framed (`⟦engine: …⟧`), and a WAIVED that quotes only a label is no waiver; brackets in the person's own
  text stay theirs, and the delivery KEPT check still quotes the published text literally. The judge may answer
  WAIVED, quoting the ruling; the row holds until the person confirms it with a reason through the existing
  `skip_rules` path ("waived by instruction, confirmed by ..."). Only the gate's record counts: a "ruling" written in
  the change or in a unit's own text is never one. A plan revision keeps a retained unit's rulings, and a Retry note
  is recorded even when a plan's own text already carries its words. A skip on a broken row is still refused. A run
  with no such ruling keeps byte-identical instructions and cache keys.
- **Container seats record QE verdicts with wicked-ledger 0.6.1 (F23).** The seat image's exact pin
  (`containers/seats/seat.Dockerfile`, `LEDGER_PACKAGE`) moves from 0.6.0 to 0.6.1, whose `get` / `list` / `search` keep a
  record's keys beyond the schema columns, so an isolated QE reviewer in a container seat sees the run's `crew_run_id`
  instead of returning INCONCLUSIVE. The seat image tag is a content hash of the Dockerfile, so each seat image is
  rebuilt on its next use.

- **An editor-plugin run's conformance cases are run by the engine on the host, and the review cites its record (e2e
  F18, DES-EDITOR-CONFORMANCE-HOST).** The `editor-plugin` preset's `test` step told the review seat to run garden's
  conformance harness, and no seat has a headless browser. The harness exited 3 on every attempt, so the review could
  never pass. A new catalog Tool, `editor_conformance`, now sits between `build` and `test`. It runs garden's fixed
  `scripts/editor/conformance.py --engine` on the host under a new jail, `NetworkPolicy::LoopbackServe`
  (`validator::serve_jail`): writes only to a private temp dir, and network only on ONE loopback port, the harness's
  own origin (bind, inbound, outbound). Studio's host page comes from crew's studio dist, never from the daemon, so
  crew's API cannot be reached from the browser running the seat-written editor.
  - Jail support: macOS (sandbox-exec) and Linux (bwrap's own network namespace). Windows has no jail and refuses
    with `unjailed_host`.
  - Inputs: crew's private Playwright interpreter and its studio dist come from the daemon variables
    `WICKED_EDITOR_CONFORMANCE_PYTHON` and `WICKED_EDITOR_CONFORMANCE_STUDIO_DIST`. Nothing is installed at dispatch.
  - The record: the engine reads the report from its own temp dir. It applies crew's required-case rule (0-6 and
    8-12, plus 13-16 for a protocol-2 editor). The cases run on the verify floor's own guarded checkout of the
    worktree's tree id (`repo_checks::checkout_guarded_tree`: hooks off, no filter driver), never on the live
    worktree, so the record is about exactly that tree. It keeps the result as
    `WorkUnit::editor_conformance`. A reviewer handed a record for another tree than the one under review sees it
    marked UNVERIFIED.
  - Outcomes: a failed case or an invalid pack is a verdict (`editor_conformance_failed`), sent back to `build`. A run
    that could not happen is a refusal (`editor_conformance_refused`), which the gate retries. The review never
    starts on a tree that did not pass.
  - The review: the `test` evaluator's brief and the isolated QE reviewer's input carry
    `[editor conformance record — unit N]`, with the rule never to run the harness in the seat. The `build` and
    `test` instructions no longer ask for it.
  - The record is a fact the review cites plus a hard gate on its own step. It is not the run's QE attributed PASS;
    QE acceptance stays a separate judgment of the editor's behaviour.
- **A Demo video is recorded by the engine on the host, never by a seat (DES-DEMO-RECORD-001, core#1249).** The
  `demo` preset's `record` step ran garden's recorder inside its seat's container, which cannot reach the person's
  app (its loopback is its own) and has no ffmpeg or browser, so no demo reached its review gate. New catalog Tools
  `demo_probe` and `demo_record` run garden's fixed `scripts/demo/demo-record.mjs` on the host under a new jail,
  `NetworkPolicy::LoopbackPort` (`validator::port_jail`): writes only to the Tool's own directories under the demo
  root and a private temp dir, network to exactly the app's one loopback port (outbound only: no bind, no other
  port). macOS only (sandbox-exec); Linux (bwrap's `--unshare-net` hides the host's app) and Windows record nothing
  and say why. The demo root is the run's evidence root, with crew's `launch.json` (the app's origin and launch
  path, crew's target, whether its rows may reach a model); a launch whose write roots cover it is refused, and the
  same admission runs again at dispatch. When the plan step passes, the engine snapshots its `storyline.json` and
  `chapters.json` into `approved/<gen>/`, bound to the run; the recorder records only that snapshot. A take
  rotates the previous one to `takes/<n>/`, is killed past 20 minutes or 2 GB, and its unit passes only on the
  engine's receipt (`UnitEvidence::demo_take`: the verdict file plus a sha256 of every file it wrote) of a PASS
  of the approved storyline with every file the plan implies. A take the host could not make is denied
  `demo_refused` (the gate re-runs the Tool); a take that ran and failed is denied `demo_verdict` (send-back to
  the plan), naming each failed chapter and its moment. Presets: `demo` is now probe → plan → record → review, and
  `demo-human-review` (probe → plan → record, the person reviewing at the record step's gate) is for an app whose
  rows may not reach a model. `wicked-garden` as a Tool command resolves through the admitted skills generation at
  preflight too.

- **A drafted document can be restyled (F8, e2e-1105).** The `interactive-draft` preset now tells the drafter to
  write every colour and font as a theme token with a fallback (`var(--wi-bg, #…)`, `var(--wi-text, #…)`, …) and
  never to declare `--wi-*` itself. Drafts used to hard-code every colour, so Slides → Style changed nothing; with
  the tokens, the theme wicked-interactive supplies re-colours every slide or page.

- **A deliver rule check that cannot run names each deferred rule (e2e-1105 F4c).** When the delivery hands back
  no pull request text, or the rules cannot be read, every rule deferred to delivery gets an `unchecked` row with an
  evidence key instead of a report with no rows. The gate still holds, and now the person can skip each rule with a
  written reason (`skip_rules`, labelled on the run, the gate and the delivery) as well as re-check it; before, the
  check had nothing to skip and "Re-check the rules" could loop forever. A deferred rule no longer in force (which
  already held) now carries an evidence key too, so it can be skipped instead of looping. A skip given when there was
  no text to judge answers only that: once the delivery hands back text, the rule is judged and a broken verdict denies.

- **Fixed: a rule's machine check no longer refuses work the rule is not about (F11).** Studio's Learn starter "Tests
  with every fix" (`check:test-fails-on-base`, no step scope) refused every new app by chat: an apps turn adds
  `queries/*.sql` and no test. A machine obligation now decides its rule alone only where a step scope the rule's
  author wrote selects it. Anywhere else a distinct judge rules whether the change is the work the rule speaks of:
  its N/A stands (an app turn is not a bug fix), and its KEPT or BROKEN means the rule applies, so the engine's
  negative finding (no test changed, or the changed tests pass on the base too) is the machine's BROKEN. An untested
  bug fix still denies.

- **The catalog by verb: gate rubrics, 16 presets, and a plan the person can send back (DES-CATALOG-002 Lane A).**
  Rubrics are data (`src/rubrics/{parity,cited-findings,fidelity-to-source}.json`): a plan step names one
  (`"rubric"`), compose appends its contract after the step's own text, refuses an unknown one
  (`unknown_rubric`) and one on an entry it does not judge (`rubric_wrong_entry`: never on `build`), and never
  changes the gate. A plan that checks parity checks it again after its last tree change (floor fill adds a parity
  `test`; an ordinary test does not count). A cited-findings or fidelity step is never seated on its gatherers'
  seats (the plan's earlier agent `understand` units, guarded read steps included). New presets: `plan`,
  `refactor`, `suite-health`, `investigate-incident`, `reconstruct`, `analyze-codebase`, `map-requirements`,
  `review-change`, `risk-analysis`, `security-review`, `privacy-review`, `compliance-review`, `decide`, `release`,
  `scaffold`, `modernize`, each described; `refactor`, `release`, `scaffold` and `modernize` require QE acceptance.
  Every Investigate, Analyze and Judge preset, and `plan`, is read-only and never delivers. `migration` checks parity at
  `verify` and again after `cleanup`; `test-plan` starts with `test-analysis`'s analyze step; `validate-docs`,
  `test-analysis` and `docs` keep their own criteria and gates. A plan-gate decision may carry the gate it
  expects (`Core::confirm_gate_expecting`, core-ts `confirmGate(…, expectOrd, expectPlanRev)`), compared inside
  the engine (`gate_changed:`). A SEND-BACK at `plan_approval` (`request_changes` with the person's note and the
  plan revision) has the lead re-plan with the note: the new revision keeps every check of the old one, is held
  for a fresh approval, and dispatches nothing; while it is re-planning nothing is approvable, and a failed
  re-plan (or a restart) re-opens the old revision with the failure recorded.

- **A disputed steering rule goes to a bounded rule council (DES-RULE-CHECK-001 rev 2, Part A).** When the
  engine's rule judge and the review seat disagree on one rule at a review or QE gate (exactly one says BROKEN),
  that rule is put to a three-seat council drawn from seats distinct from every party (the creators and authors,
  launch-excluded seats, the judge that ruled, the reviewer as it launched), by key and by identity; only seats
  whose launched executable is their declared, shipped CLI sit. The ballot is nonce-framed, its fields bounded, and
  a ruling stands only on consensus of the votes that pass the bars (a KEPT names a changed file; a NOT APPLICABLE
  quotes the rule's own words and contradicts no fact the match established; a KEPT resting on the person's
  instruction is a waiver). Anything short of a ruling is the new `disputed` status, which holds like `unchecked`
  and takes `retry_rules` / `skip_rules` wherever a rule layer is in the unit's denial record, including at
  `review_adjudication`. Bounds: 3 councils per gate attempt, 6 per run (charged durably before each starts), one
  rule council at a time per host (a lock under `/tmp`; none where it cannot be taken), one 300 s deadline per
  council that the slot, the seat permits and every ballot are measured against. Receipt rows gain `origin` (kept
  through the cache), `judgeIds`, `evidenceComplete`, `reviewer` and `council`; the rework brief names a rule a
  council kept over the reviewer. Team councils are unchanged, except that a host ballot now drains both pipes
  under its deadline on every exit (a descendant holding the pipe after a clean exit no longer hangs it) and
  keeps at most 8 MiB of output.

- **A rule whose subject is the delivery is deferred at review and QE, and checked at the deliver step (SWAP 6).**
  `learn-linked-issue` (the PR description) was unchecked at review and QE and held every job twice. A rule carrying
  `obligations: ["evidence:delivery"]` (rule data, nothing the creator writes) is now `deferred` at review and QE
  (no hold; not applicable on a run with no deliver step). Once the deliver command has written the pull request
  text it publishes to the file the engine names (`WICKED_DELIVER_TEXT_OUT`, crew's deliver script), the deliver
  step judges exactly the rules the reviews deferred against that text, on a seat distinct from the creators: broken
  denies, unchecked holds (no text handed back holds too). Every other rule keeps "unchecked holds". Known: a
  retry at the deliver step's hold re-runs the delivery command (crew adopts the open PR).

- **A rule the person's own instruction conflicts with is WAIVED, which the person confirms; a rule naming the job's
  repository applies (coord, from the E7 rerun).** The rule-check judge is shown the person's instructions (the
  task as they wrote it, the rules block taken out) and answers a rule they conflict with `WAIVED — "<the
  instruction, quoted>"` (a quote the instructions do not contain is no answer); a KEPT that rests on the
  instruction ("the intent forbids touching tests, so I judged the explicit instruction to govern") is a waiver too,
  never a keep. A waived rule holds the gate (`rules_unchecked`) until the person confirms it with a reason
  (`skip_rules`), labelled "waived by instruction (…), confirmed by <who>: <reason>" on the gate and the delivery;
  never skipped silently. `match_rules` (core-ts `matchRules`) gains `job.repo` and `job.paths`: a rule whose
  statement or source document names the job's repository, or whose statement names a changed file, **applies**
  (a tiny-math rule came back "may apply" on the rig); `MatchRule` reads `statement` and `source_ref`.
- **The review step checks every steering rule in force, with evidence, on a judge distinct from the creators;
  a rule can carry a machine check (DES-RULE-CHECK-001 S2 + S3; core#1273 items 1-3).** A review (Evaluator) unit's
  gate reads the project's in-force rules from the policy store (never the launch brief), matches them against the
  run's own facts (every step's `unit-<n>` / phase / catalog tokens, stamped at dispatch; the changed files' languages
  from git's NUL-delimited path list; the diff), and sends every rule that applies or may apply to judge seats
  distinct from the work's creators: no seat whose key, or any binary it may run (quote-aware), is a creator's or one
  a creator ran; no creator fallback; a creator binary that is not recorded holds. The evidence is the engine's diff
  against the recorded run base, read from the engine's own snapshot of the worktree (no index flag hides an edit;
  forced to text) plus the floor's per-check outcomes; the
  creator's transcript is never in the prompt. Batches of at most 8 rules, every field whole (statement, criteria,
  obligations; no 600-character cut), at most 3 calls at once; a batch grows past 8 only to stay within 2 rounds
  (100 rules of ordinary length: 6 calls of 17; a dropped answer adds a round of single re-asks, long statements more calls; machine-backed rules judged after the machine add their own rounds), and splits by bytes so the prompt
  stays one argv argument (a rule too long for one is unchecked, saying so). The judge sees each rule's match facts. Answers count only inside a
  per-call nonce frame (`BEGIN VERDICTS <nonce>`), one `RULE <id>: KEPT|BROKEN|N/A — <cite>` line each, a KEPT citing
  a changed file; a rule a batch did not answer is asked alone, then **unchecked**. A seat that fails as a seat is not
  asked again by the check; a stopped run makes no further call. **Machine check:** a rule carrying
  `obligations: ["check:test-fails-on-base"]` is not applicable when no source file changed, **broken with no model
  call** when source changed and no test did (the E7 case: a bug fix with no test), and otherwise the changed tests
  run on the base tree through the repo-checks floor (the base's tree plus the test files, checked out clean),
  beside the judge batches (the test blobs taken from the engine's snapshot, no hooks or filters, the checkout held
  to its tree): a test that fails there is evidence a distinct judge weighs (does it assert what the rule asks?),
  tests that pass there too are broken; an inline test or a repo the floor cannot run goes to the judge, saying so. Outcome, deny-dominant: a **broken** rule denies the gate (`rule_check`,
  escalation class `rule_broken`, never the review loop's adjudication), naming each rule and its cite; on a diff too large for one call only a BROKEN verdict counts (the rest hold); an
  **unchecked** rule holds it (`rules_unchecked`, ahead of the judge's own holds), where the person can re-run the
  check on the same work (`retry_rules`) or skip an unchecked rule with a written reason (`skip_rules`, `amend` =
  `[{id, reason}]`; bound to that rule's content and evidence), the step not running again. No answer that counts
  the unit (landing it at review adjudication, the operator's judgment, a QE skip) is taken while one of its rules is
  broken or unchecked. Every rule's row (`kept |
  broken | n_a | unchecked | skipped | waived`, how: `fact | judge | machine | cache | operator | none`, reason, cite, judge,
  rule and evidence keys, full SHA-256) is on the gate receipt (`AssuranceReceipt.rules`) and, worst row per rule, on
  the delivery receipt; a skip carries its reason there. A re-review reuses every verdict whose rule content and
  evidence are unchanged.

- **`matchRules`: which in-force rules a job is checked against, each with the facts that decided it
  (DES-RULE-CHECK-001 S1).** crew's launch brief listed a project's rules in severity order and stopped at 20, so on
  the end-to-end pass a bug job's brief carried 14 MCP-server and review-loop rules ahead of `learn-tests-with-fixes`
  and left it out. `wicked_governance::match_rules` (core-ts `Core.matchRules`, `{rules, job}` in, `{matches}` out)
  answers one match per rule, none dropped: **applies** (a fact selects it), **may apply** (nothing decides it yet),
  or **not applicable** (a recorded fact rules it out). The facts: no step of the job selects it, with `select_any`'s
  own semantics (each step's literal tokens: `unit-<n>`, phase id, catalog id; exclusion dominates per step); its
  `applies_to` names only tool tokens, which the MCP and editor gates judge per call; another project; a facet or a
  trigger the diff does not meet. A fact not known yet decides nothing: at launch a run's steps are not known (it may
  be planned into catalog steps), so step scopes stay "may apply" with that said, and there is no diff. Pure: no
  store, no model. Ships to crew with the next core-ts release; crew lists every rule as "may apply" on an engine
  without it.
- **`judgeMcpCall`: one MCP call judged WITH its arguments, recorded nowhere (crew#1337).** crew's data gate judged
  a live source's call (`mcp:<source>/<tool>`) by the unit's tool list, which judges every call with no arguments by
  design, so an operator rule whose `trigger.contains` matches the call's arguments (a word in the SQL) never fired
  for it. `judge_mcp_call` (core-ts `Core.judgeMcpCall`, `{token, call}` in, the `evaluateMcpCall` verdict out) runs
  the same `evaluate` with the call's own arguments and appends no claim: the gate records that call itself, and a
  first-use ask it admits on the person's per-source switches leaves no waiting-for-approval claim. A deny that
  fires on the arguments dominates the first-use ask, as on a call. The tool list still judges with no arguments.
  Ships to crew with the next core-ts release; crew falls back to the list on an engine without it.
- **A plan approval carries the operator's note (crew#1139).** At a `plan_approval` gate an approve's `amend` was
  refused ("a plan_approval gate takes an edited plan, not amend text"), and the binding refused `amend` beside
  `planJson`, so an operator who wanted "go ahead, but keep the list in the fixture" had to approve and correct the
  work at later gates. The note now rides the answer, with or without an edited plan (`HumanDecision::EditPlan` gains
  `note`). It is staged with the answer (`StagedRelease.note`, durable on the pending `gate.decided`) and lands when the
  release applies, after an edit's re-plan, on the first creator step at or after the cursor (else the cursor step),
  the way `amendScope: "creator"` does: appended to the instruction, recorded as an operator ruling, and announced as
  `unitReworkAmended{scope: "creator" | "cursor"}`, idempotent across a restart. The gate's recorded answer carries it.
  A refused edit re-opens the gate and lands nothing. `amendScope` does not apply at a plan gate (the binding still
  refuses it beside `planJson`). core-ts: `Core.supportsPlanGateNote()` says the addon carries it. Ships to crew with
  the next core-ts release.
- **An MCP ask says whether the server's first use is its only reason: `firstUseOnly` (crew#1333).** On a store
  with the `mcp-defaults` pack, MCP-POSTURE-READ (an allow) fires on every read, so a read's first-use ask names
  `[engine:mcp-first-use, MCP-POSTURE-READ]`, and an operator's own asking rule leads with `engine:mcp-first-use`
  too while the server is unapproved: the rule ids cannot tell the two apart. The engine now reads the policies'
  claim before the first-use override and marks the ask `first_use_only` when they alone would let the call run
  (no deny, no `mcp:approval` obligation). The call verdict, the unit's tool list entry (`listMcpTools`) and the
  preview cell (`previewMcpCalls`) carry it as `firstUseOnly`, on the wire only when true. Rule ids and the claim
  (the receipt) are unchanged. crew's data gate admits exactly that ask for a live source, whose per-source switches
  are the person's consent; every other ask, and a deny, stands. Ships to crew with the next core-ts release.
- **D-7 narrows: an Apps unit is refused write and destructive tools only; its reads go to crew's data gate
  (DES-KNOWLEDGE-DATA-001 §9.3, which narrows DES-APPS-001 §5.2).** Every unit of an `apps-turn` or `apps-publish`
  run (builder, reviewer, QE, the QE reviewer turn, the check Tool's token) was refused every brokered MCP call and
  listing. It is now refused a tool only when the tool's class (the one derivation, `classify`: no hints is `write`,
  an operator's override wins) is `write` or `destructive`, registered or not, in every mode; a `read` goes on to
  the gates every unit passes (D-5, D-1, policy, first use). Rows, query and visibility stay crew's data gate: crew
  hands every live-source tool to the engine as a read and decides with the person's per-source switches, which the
  engine cannot read. The rule id `engine:apps-no-source-tool` is kept. The apps-turn and apps-publish prompts say
  "never call a write tool or an action" instead of "no source tool". Ships to crew with the next core-ts release.
- **A one-shot answer step may declare `answer_only`, and a short correct answer is then an answer (crew#1311, rig
  run 0f5beafa).** crew's one-shot seat turn (the standing-order parse, and "Ask a question of this data") launches
  one read-only `understand` step that nobody reviews; crew parses its answer and a person confirms it. A correct
  192-character drafted query failed the substance floor's 200 characters as "no reviewable substance" and parked
  the run at an escalation gate nobody saw. `answer_only` (a `PhaseDef` and plan-step field, carried onto the unit)
  gives such a step the floor core#970 gives a human-confirmed answer step: an answer must exist, and an empty or
  whitespace-only one is still rejected. It holds only where the floor's purpose (a near-empty phase starving the
  units behind it, or an evaluator reviewing nothing) cannot apply: `WorkflowDef::validate` refuses it on a phase
  that executes code and on any phase but the def's last (`invalid_def` for a plan, including one that floor fill
  extends past it). Undeclared phases keep the 200-character floor. Needs a core-ts release before a crew release
  sends it (`PlanStep` refuses unknown keys).
- **A review unit can read the work it reviews (rig runs 2e6059da, 968e8c7c, d5374efa, b4f0f93f).** Every interactive
  draft, edit and chat run declares its deliverable inbox under the state home (`<state home>/interactive-drafts/<doc>`)
  as its extra write root. Three things kept the review from it. (1) A read-only unit's container mounted only its
  notes root, so the draft did not exist in the seat: the run's declared write roots are now READ roots of every unit
  (mounted read-only, admitted by the gate hook; what a read-only unit may write is unchanged). (2) Claude's deny
  fence over the state home (the registry's `Read(<sh>/interactive-drafts/**)` and the blanket `Edit(<sh>/**)`) beat
  every allow, so the claude creator could not write its draft and the claude reviewer could not read it. In a seat
  container the fence now opens around the run's declared roots the container mounts: Read for every such root,
  Edit only where the seat may write it, and every other mounted entry there stays denied by name. The host floor
  keeps its rules. (3) A codex review of an unbound run was told to run its commands in its tree spelled
  `/var/folders/…`, which the Linux seat mounts at `/private/var/folders/…`, so every command, `/bin/sh` included,
  failed `No such file or directory`. The instruction now names the paths as the seat mounts them.
- **The live output stream carries the whole text.** A flush over 2 KB was head+tail elided, and a CLI hands a whole
  assistant block as one chunk, so a 3 KB chat answer streamed with `[… N bytes elided …]` in its middle. An oversized
  flush is now split into consecutive deltas of at most 2 KB; only a single flush past 16 KB is elided first.
- **The first-party Document editor may load web images and fonts.** Only `wicked-page` had a rule for
  `network.media`, so the Document's grant read `ask` and it asked on every open. New insert-only rule
  `EDITOR-BUILTIN-DOC-MEDIA` (a store seeded before it gains it at the next boot); a pack editor still asks.

- **Four new built-in workflows fill the catalog's gaps (lane wf-catalog).** Each is data over existing catalog
  entries and garden skills (`src/presets/<name>.json`), described for the picker (C2) and pinned by a launch test.
  `docs`: scope → write the Markdown docs (a `build` step, so the run delivers its pull request by default and the
  evidence floor applies) → an independent `critique` check of every claim and of every change the run made, held
  for a person when it does not pass. `test-plan`: recon → one risk-ranked `docs/test-plans/<slug>.md` (`build`) →
  check. Two read-only reports with no creator, no PA scope and nothing that executes code: `validate-docs` (list
  the docs' checkable claims → verify each against the code) and `test-analysis` (coverage gaps, test smells and
  flake signals → verify). None requires QE acceptance (they do not change the application). Crew's workflow
  catalog files them under Create › Documentation, Analyze › Validate documentation, Test › Planning and Test ›
  Analysis.
- **The requirements read gives the engine's verdict on each listed row.** A build emits a requirement for every
  product unit an extraction page annotated, behaviour or not, and a later classification change leaves those rows in
  the list while the share stops counting them: on the rig wicked-crew listed 5,770 rows under a header of 3,476 real
  and 836 placeholders, and the other 1,458 were TypeScript shapes (#1238), 441 of them with a stated rule, so the list
  showed more "real" rows than the header. A reader of the document alone can only guess "real" too: a risk-only
  unit's synthesized fallback rule carries the risk note's own confidence. `requirements_graph_for_repo` (core-ts
  `getRequirementsGraphForRepo`) now also returns `rows: { <domain>: { <REQ-NNN>: { real, uncounted } } }` (null when
  nothing is built): `real` is `classify_node`'s resolve verdict, `uncounted` is null when the share counts the unit,
  else `"structural" | "not_product" | "unindexed"`. Both are decided in the same recompute pass that counts
  `coverage` (`recompute_front_half_coverage_for_rows`, over the units `load_domain_graph_with_units` read with the
  rows), so each counted row gets the verdict the count used; with the build not behind the store, the rows with
  `real` and no `uncounted` number exactly `coverage.real` (behind it, units mapped since the build have no row yet).
  A row from a build before `code_symbol` has no entry: no claim either way. Additive: `graph`, `coverage` and `build` are unchanged.
- **A TypeScript shape is not a behaviour.** The requirements minimum counted every `Interface` as behaviour, while
  a `TypeAlias` was structural: on wicked-crew 915 of the 2,174 placeholders the seat could not state a rule for were
  TypeScript interfaces (459 of them wire types). A TS interface is erased at runtime, so it now counts only when the
  graph shows behaviour: its own outgoing behaviour edge (the `Module` rule's set), a member with one, or a member
  outside its declaration (a class merged into the same symbol). Its method signatures (members inside
  the declaration, no behaviour edge) are structural too. Interfaces and traits in other languages keep counting:
  Java interface constants, C# property bodies and Scala trait initializers can execute and are not always
  extracted, and estate gives overloads one symbol, so a `…;` signature does not prove the symbol has no body.
  Constructors are unchanged. Rules already stated on a shape stay in the graph; they leave the share's numerator
  and denominator together. wicked-crew: 62.0% (3585 of 5786) → 72.7% (3144 of 4322), placeholders 2174 → 1157.
- **The requirements read says which build it lists.** crew's requirements list is the last graph BUILD and its
  header is the store NOW, and nothing said so: on the rig wicked-crew listed the 04:59 build (1,383 real, built under
  the old placeholder-counting gate) under a header counting 3,585 real, after a run mapped 2,223 more and stopped at
  the repeat ask before `domain-graph`. The read overwrote the build's label with the live one, so no reader could tell.
  `requirements_graph_for_repo` (core-ts `getRequirementsGraphForRepo`) now also returns `build: { generation,
  coverage }`: the build record's generation and the label that build persisted, verbatim (`null` coverage when it
  persisted none; generation 0 for a graph persisted before the build record existed), read in the same consistent
  pass as the rows (`load_domain_graph_with_build`). The rows are read before the store is counted, so a build or a
  mapping committed in between shows as a difference. `build` is null when nothing is built. The comparison is of
  counts, which is what the header shows: equal counts mean the header counts what the list holds, not that every
  statement is unchanged. Additive: `graph` and `coverage` are unchanged (`label_domain_graph` puts the live label on
  the read, as before).

- **The requirements minimum counts real requirements only (#1233, operator decision 2026-11-01).** The 80% minimum
  counted every accounted behaviour, risk-flagged placeholders included: pi-governance read 100% with 3 real
  requirements of 120, and a wicked-crew page that stated 3 rules for 500 units still lifted the share 83% → 89%.
  - *The gate.* `meets_minimum`, `coverage_verdict` and `assert_front_half_coverage_min` count resolved behaviours
    only (`real_pct`, which replaces `mapped_pct`): "23% real requirements, minimum 80% (1362 of 5786 behaviours;
    4397 placeholders, 27 unmapped)". Placeholders still become `review` requirements in the graph.
  - *The denominator.* A behaviour-kind node in a test, spec or fixture file, or in a data, manifest or document
    file (`is_product_file`, the same patterns garden's extraction uses) is not behaviour-bearing; the report counts
    them as `not_product`. pi-governance's 120 were 109 JSON keys, 8 test functions and 3 product functions.
  - *The label.* `metadata.coverage` and `requirements_graph_for_repo`'s coverage are `{real_pct, min_pct,
    behavior_bearing, real, placeholders, unmapped, not_product}` (schema bundle 1.3.0). The coverage report also
    lists `placeholder_nodes`, so garden's next page can revisit them.
  - *The coverage step.* Its criterion says real requirements (new validator pin `9fddcc159580ed33`; the script is
    unchanged, the binary decides). The page review lists an empty statement whose source shows a rule as a missed
    rule and fails a page that leaves most sourced product units empty.

- **A power-mode orchestrator proposes a memory for what it witnessed.** The orchestrator loads the floor skill, but
  it works to the power brief's turn protocol, and the brief never named the floor's memory rule (garden A7). On the
  rig, a claude orchestrator fixed a test script that fails on Node 22, gave the reason in a `DECISION:` line, and
  proposed nothing. Both runs showed this. The brief (`power::orchestrator_brief`) and every later turn's prompt
  (`power::continuation_prompt`, since a restarted session never read the brief) now carry `power::MEMORY_DIRECTIVE`.
  Before each `CHECKPOINT:` or `HANDOFF:` line, the orchestrator proposes what bit for a reason the code doesn't show
  (a command that failed because of the toolchain, the environment or the setup, and what made it pass; a tool trap;
  an operator ruling). It uses the floor's one-line shim (`estate_memory.py --readonly propose`), which files the
  proposal under the run, the unit and the seat. Each learning is proposed once, at most three a session.

- **A domain-extraction run keeps mapping until the target, or until the operator says stop.** One run mapped one
  page (300 behaviours) and ended, so wicked-crew (8,109 behaviours) needed about 27 runs to reach the 80% minimum.
  - *A bounded loop over a run's own steps.* A Tool phase may declare `repeat_from: <earlier phase>` (a `run` plan
    step only; the range may hold no `deliver`, no `consent_before` gate and no other loop, refused at registration).
    When its unit PASSES, the last `wicked-repeat {"next": …}` line of its output decides: `continue` re-arms every
    unit from the target through the loop step at fresh attempts (new event `stepRepeated {ord, fromOrd, pass,
    line}`); `ask` stops the run at a `repeat` gate offering the command's own choices as `consent:<id>` tokens (the
    consent gate's grammar, so every door that carries a consent choice carries these) plus reject (stop: the run is
    cancelled and what it did is kept), and a choice re-runs the step with `WICKED_REPEAT_CHOICE`; `done`, no line or
    a malformed one moves on. Every run of the step gets `WICKED_REPEAT_PASS`. Only a Tool unit whose def declares the
    loop is read (a seat could print the marker); the engine stops a loop at 200 passes whatever it says.
  - *The preset loops.* `domain-extraction` gains the host step `extract-next` (garden's `next_page.py`) after
    `extract-apply`, looping back to `extract-prepare` until the repository's target, with the budget's ask (map
    more, lower the target for this repository, or stop). The page review's instructions say the run maps page by
    page.
  - *A repository's own target.* `wicked-core requirements-target [--set N | --clear]` keeps it in the repository's
    estate store; `coverage --min-coverage-pct` (bare), `domain-graph` and `requirements_graph_for_repo` hold the
    graph to it before the daemon-wide minimum.
- **A unit's floor, QE reviewer, team and judge no longer wait on each other.** After the seat's turn the engine
  ran the rest of a unit one step at a time: the isolated QE reviewer, then the team's final pass, then the judge,
  then the repository's checks. On rig run 5a88dcb6 (crew#1244) that put 86 s of team and judge in front of the
  creator's 4.7-min floor, and the team's 1.5-min final pass behind QE's 3-min reviewer. Now a floor that runs on a
  clean checkout of a known tree (the guarded verify tree, or the creator's tree through the pinned git dir) starts
  on its own thread as soon as the turn ends, and the QE reviewer runs alongside the team's final pass. The judge
  still follows the team (it reads the team's ledger and leaves its monitors out), the final worktree guard is
  still the last comparison, and a floor that would run in the live worktree still runs last. The same checks,
  judges and gates run; only the order changed. The judge's live note now reads "judge: a judge seat is reviewing
  the change"; once the judge is done, the floor's own note says it is still running.
- **Each reused check says so on its own row.** A verify floor that reused the creator floor's checks said so at
  the top of `repoChecksEvaluated` (`reusedFrom`), but each reused row repeated the creator floor's `durationMs`
  and retries unmarked, so a reader of one row saw the test suite run again. Each reused run now carries where
  it came from (`CheckRun.reused_from`; on the wire `checks[].reusedFrom: {phase, ord, attempt}`, declared on
  core-ts's `RepoCheckRunJson`). A check that ran on this floor carries none, even beside a reused check of the
  same name.
- **The requirements graph lives in estate and is read from there (operator ruling 2026-10-31).** `wicked-core
  domain-graph` already saved the graph into the repo's estate store (domain, requirement and business-rule nodes,
  `SatisfiedBy` edges to code, corroboration on each requirement). Now it is the only copy:
  - `persist_domain_model` replaces the previous build whole (old nodes with all their edges) in one batch, so the
    store holds exactly the latest build, and stores the requirement and domain documents and rule provenance on
    their nodes. `stabilize_requirement_ids` gives each requirement the id the previous build gave the same code, so
    ids (and crew's overrides keyed on them) follow the code when behaviours are added or deleted. A build record
    beside the graph keeps the generation, the model metadata and every requirement number each domain has used:
    a retired id is never reused, an empty build reads back as built, a read that overlaps a rebuild starts over, and
    a build numbered against an older generation is refused.
  - The new `wicked_governance::load_domain_graph` reads back the build's exact document (it validates against the
    domain-model schema),
    and `repo::requirements_graph_for_repo` wraps it as `{ graph, coverage }`. core-ts exposes the same read as
    `getRequirementsGraphForRepo`. The coverage label comes from the store's own counts at read time, checked
    against the configured minimum.
  - `domain-graph` writes `requirements_graph.json` only when `--out` names it, as an export for garden's hermetic
    emit lane and ad-hoc use. The preset writes no file into the checkout, and `REQUIREMENTS_GRAPH_REL` is gone.

- **domain-extraction reviews the page it mapped, not the whole repository.** A run maps one page of a
  repository (the hub-first worklist, up to 300 behaviours by default), but the floor's generic `critique` judged
  that page as an incomplete domain model and failed every run of a large repository (rig run 7588cff1 on
  wicked-crew, 8,109 behaviours). The preset now carries its own `critique` step between `extract` and
  `extract-apply` (so the floor adds none). Its instructions judge the stated rules: they are grounded in their
  unit's source, they state requirements rather than describe code, and their confidence isn't inflated.
  Completeness stays the coverage step's question, against the configured minimum.
- **The repo-checks floor can run in a fresh Linux container (DES-FLOOR-CONTAINER).** On a macOS host every
  process a check spawns paid for endpoint scanning and the sandbox profile: one crew full-suite floor took 79-123
  min under load. With `WICKED_FLOOR_RUNNER=auto` (the default) a macOS host whose container runtime answers runs
  each floor side in its own fresh container from `containers/checks/node22-rust.Dockerfile`
  (`wicked-checks-floor:<hash>`, built on first use); the base gets a fresh container per base export, prepared only
  when a base check needs it. The tree is streamed in as a tar the engine writes from git's objects (no bind mount,
  no smudge filter) and is compared after every check: a check that rewrites a tracked file stands for nothing.
  `--network none`, a read-only root, every capability dropped, uid 1000, and a memory cap (`WICKED_FLOOR_MEMORY`,
  default `6g`; cargo jobs sized to it, debuginfo and incremental off). `node_modules` comes from a read-only volume
  a networked install container filled with a fixed `npm ci --ignore-scripts` (keyed by the lockfile, every
  manifest and `.npmrc`), the cargo registry from a shared read-only volume `cargo fetch --locked` filled with the
  repository's `.cargo` configuration left out and compiler wrappers overridden, and the cargo target is a volume
  per check-scratch leaf and side, removed with the leaf. `node_modules` and target volumes are held to the check
  cache's caps against the runtime VM's disk, never while a floor leases them; the shared registry is outside the
  caps. An OOM kill during a check, or a container that stops answering, is `could_not_run` (floor infrastructure),
  never a failure of the change, whatever the check's exit code. `container` refuses the floor when the container
  cannot run; `sandbox` keeps the host floor; `auto` falls back to it with the reason, but only for what the
  container cannot do (a dependency install that fails on the repository's own inputs stays the floor's evidence).
  Linux hosts and test harnesses keep the host floor unless the switch is set. Results a later floor may stand on
  (creator records, journals, base records) carry the runner, so a container result never stands in for a host one.
  Every report and `repoChecksEvaluated` say which ran (`floorRunner: {runner: container | macos-sandbox |
  linux-bwrap | none, fallbackReason, image, memoryCap, caches, …}`). Checks see `WICKED_CHECKS_FLOOR=container`;
  the 8 tests that need an OS write boundary armed inside the floor skip under it with a disclosed line (CI runs
  them on ubuntu, macOS and Windows). The worktree snapshot now runs no repository hook. `wicked-core floor run
  --repo <dir> --base <commit> [--full]` runs one floor and prints the report. Measured on this host: crew's full
  suite floor 108 s (test 79 s) against 79-123 min on the macOS floor; core's floor 531 s against a 29.9 min test
  check.

- **domain-extraction maps on the seat container floor: the host prepares the seat's work and applies what it
  states (wicked-garden#1362).** A container seat has no `wicked-core`, no `wicked-estate` and a read-only store, so
  `extract` mapped nothing ("Generate it" produced 0 items). The preset gains two host Tool steps around it:
  `extract-prepare` (after `analyze`) runs garden's `prepare_worklist.py`, which writes the hub-first worklist of
  unmapped behaviours in tracked files to `.wicked/domain/worklist.json` in the run's worktree. `extract-apply`
  (after `extract`) runs garden's `apply_rules.py`, which checks the seat's `.wicked/domain/rules.json` against its
  closed schema and the store, refuses what is outside it or about files git does not track, writes the rest with
  the harness's own validation and writes `coverage-report.json`. `coverage` now waits for `extract-apply`. Both
  steps run garden through the admitted generation's launcher (`$WICKED_GARDEN_ROOT`, never PATH) with
  `{code_graph_db}` / `{repo_root}` bound as whole arguments. Seats never gain write access. Needs garden with
  these scripts (wicked-garden#1363).

- **The power-mode orchestrator hears the person's personality: `LaunchOptions.voice` (core#1216).** A launcher
  passes the person's voice block (their personality for the run's project) on a power launch; the engine keeps it
  on the run (`power.voice`) and appends it LAST to the orchestrator's brief, behind a governance line: it shapes
  only tone and habits, never the rigor, the gates, the checks, the reviews, QE or what the seat may do, and the
  CHECKPOINT / HANDOFF / APPROACH / DECISION formats stay as given. A rework round hears it again, and every later
  turn restates it (a carrier may start a fresh session). The PA's scope step, the hand-off's reviewers, judges and
  QE are briefed without it (under reduced assurance a reviewer on the orchestrator's own seat and posture resumes its
  session, history included: the disclosed creator-seat waiver). Ignored on a phased run;
  over 4096 bytes refuses the launch (nothing persisted); an older addon drops the field.

- **A creator whose deliverable is not code can run in a seat container.** The container floor refuses a worktree
  whose git pointer has no git dir pinned from the registered repository (`verify_linked_worktree`, fail closed), and
  that pin rides the unit's worktree baseline, which dispatch took only for guarded or default-floored units. A
  creator with `executes_code: false` followed by a verifying phase (domain-extraction's `extract`, a `produce` step
  before a verify) got none, so every container seat refused it with `root_unresolvable` and the run could not go
  on (rig run a4c6a389, on pi and on claude). Dispatch now takes the baseline for every bound agent unit; what it
  triggers stays keyed on the unit's own flags (the guard on `worktree_guarded`, the tree-changed floor on
  `default_floor`), so the unit gains the pin (and with it the seat dependency install's git dir), the seat secret scan, an author probe
  taken from that baseline, and the usual clear-and-retake when a gate on it is approved; no guard, floor or judge. The domain-extraction e2e asserts
  `extract` reaches its seat pinned.

- **A live token meter for a working step: `usageProgress`.** A unit's `cliUsage` lands when the attempt ends, so a
  long chat turn or a power build showed no tokens until it was over. The seat's own stream now feeds the attempt's
  running TOTAL to the run as `usageProgress {session, ord, attempt, at, inputTokens, outputTokens, costUsd}` (fresh
  + cache input, as `cliUsage` counts it): claude from each assistant message's usage (a message's repeated blocks
  count once), pi from each `message_end` (with its stated cost), codex at each `turn.completed`. One frame when the
  total changed, at most one per 3 s; a total held by that limit is sent on the next heartbeat tick or when the
  stream closes. The total is the attempt's (a power build's turns add up, as its `cliUsage` sums them) and the main
  loop's (a claude subagent's messages are left out, as `result.usage` leaves them out); claude's live output count is
  a lower bound (its envelope's `output_tokens` is set at the message's start). `costUsd` only where the stream states
  one, else `null`; the attempt's `cliUsage` stays the record. Logged with the run (crew's in-flight check reads it);
  not mirrored to the bus.

- **A seat's `ask` can let the operator pick several choices (guided asks).** `AskRequest.multi: {min?, max?}`
  (`openAsk` JSON `multi`) makes a question multi-select: it needs `choices`, and the bounds default to 1 and every
  choice (`1 <= min <= max <= choices`, checked after duplicates go). Its `elicitationCreated` frame says
  `propType: "array"` and carries `multi: {min, max}` (absent on every other question, so the legacy frame is
  byte-identical). The engine checks the answer against the question it answers: a JSON array (or that array as JSON
  text) of distinct choices within the bounds, recorded as the array's JSON text in the choices' order; anything else
  is refused and the question stays open.

- **A repository's requirements graph can now be generated: it lands where crew reads it, at a configurable minimum
  coverage, mapped hub-first, with each item's corroboration (core#1213; operator ruling 2026-10-31).**
  - *Path.* The `domain-extraction` preset's last step runs `wicked-core domain-graph --db {code_graph_db}
    --repo-root {repo_root}`; under `--repo-root` the default out is `<root>/.wicked-estate/requirements/
    requirements_graph.json` (`REQUIREMENTS_GRAPH_REL`), the path crew's `GET /repos/:id/requirements` reads. It used
    to be `--out requirements_graph.json`, i.e. the run worktree's root, so a finished run still answered
    `notGenerated`. The e2e test now runs the preset's real argv and reads crew's path.
  - *Minimum coverage, 80% by default.* The graph is built once the mapped share of behaviour-bearing nodes reaches
    the configured minimum: `--min-coverage-pct`, else `WICKED_REQUIREMENTS_MIN_COVERAGE_PCT` (crew exports its
    `requirementsGraph.minCoveragePct` setting), else 80. Exact integer arithmetic; 100 is exactly the old
    `unaccounted == 0`. Below it `domain-graph` writes nothing and says "N% mapped, minimum M% (… of … behaviours)";
    the mapping already done stays in the estate store, so the next run continues from it. `wicked-core coverage
    --min-coverage-pct` writes the report and exits 3 below the minimum; the pinned coverage validator's recompute
    branch now runs it (new pin `313df7270f380e53`; the validator runner hands it the variable explicitly), and the
    no-store file fallback still demands 1.0. A coverage denial leads with the same sentence.
  - *Coverage label.* The graph carries `metadata.coverage` (`mapped_pct` floored, `min_pct`, counts).
  - *Corroboration.* Every requirement carries `corroboration`: `validated` when two or more independent sources
    support it (distinct non-test callers, tests, docs naming it, extractor seats beyond the first), else
    `unconfirmed` with a `why` code and sentence (`unindexed_file` when a tracked source file the index skipped names
    it — estate#374's shape —, `dead_code`, `config_only`, `single_caller`, `test_only`, `doc_only`,
    `extractors_only`). It also rides the persisted requirement node's metadata.
  - *Schema.* domain-model 1.1.0 (bundle 1.2.3): the two optional fields; `schema_version` accepts 1.0.0 and 1.1.0;
    `domain-graph` emits 1.1.0, and a 1.0.0 build keeps the 1.0.0 shape (an unknown version is refused).
  - *Partial builds stay honest.* A requirement's id is its node's slot among the domain's behaviour-bearing nodes,
    mapped or not, so ids (and crew's overrides keyed by them, and the persisted `SatisfiedBy` edges) stay put as the
    mapping grows; a description alone never becomes a requirement (the coverage gate's own predicate); extractor
    seats are counted by annotation author, never provenance; a set-but-invalid minimum is an error (exit 1, the
    validator passes it through so the gate fails closed), never 80.
- **A floor override carries to a later floor on the same tree when it fails on what the operator ruled on
  (core#1186).** The override now records the failure's identity (`floorOverride.fingerprint`) and, where the floor
  showed it complete and file-qualified, the failing tests (`floorOverride.failing`, `<dir>|<check>: <test>`), both
  additive. A later failed floor of the same run on the same tree and base stands on the override, labelled
  "override carried from <phase> (unit N), same tree", when it holds a copy of that very failure (a verify floor
  that reused it, whichever attempt the override was given at; an unchanged-tree rework round, only when nothing
  else denied behind the floor) or, for a fresh run, when both lists are complete and every test failing now was
  ruled on. A list is complete only for a `rerun … by: "file"` check whose runner's own count matches its ids, with
  no error outside a test and nothing capped (`checks[].failuresCompleteIn`); libtest names never are, because they
  do not name their target. A test not ruled on, a list not shown complete, a timeout, another tree or base, the
  deliver unit, a tool step and an operator's explicit re-run still ask. Rig run acf30461 asked again at verify
  because the verify floor reused attempt 0 while the operator had overridden attempt 1.
- **Live tool activity for codex and pi seats, and a heartbeat for every quiet seat.** On rig run 1d372696 a codex QE
  step read "Codex Working on Check…" with no activity for 20+ s: `toolActivity` came only from claude's stream
  (#1195). The same frames (and the same `wicked.run.tool.*` bus mirror) now come from codex's `exec --json` items
  (a command's start and exit, its `bash -lc` wrapper unwrapped; a file change; an MCP call; a web search) and pi's
  `--mode json` tool executions, in claude's tool words and under the same budget and redaction. A seat that sends no
  frame for 15 s, whatever its stream (copilot's `-p` text, opencode, agy, a thinking claude), gets one
  `toolActivity {state: "working", kind: "working", id: "working-<attempt>", target: "last output N s ago"}` per 15 s
  while it stays quiet, sent from the runner's poll loop (bus `wicked.run.tool.working`; crew api-types 0.151.0).
- **The automatic floor-retry round is scoped to the failing checks, and a no-change answer is checked against the
  tree.** Rig run ea73afc0's retry turn answered NO CHANGE NEEDED for the failures but also applied a team member's
  unrelated Windows advice: the tree changed, the whole floor ran again (27 min), and the review then failed on that
  edit (another 32-min floor). Every variant of the round's note now says the round is only for the failing checks
  (no refactor or follow-up, and no reviewer or team advice unless the failing checks need it; other advice waits
  for the hand-off's review) and that a no-change answer must leave the tree as it is. The fold reads a NO CHANGE NEEDED answer as one only while
  the measured tree is unchanged; an attempt that said it and changed the tree is a change, and its floor denial now
  opens with "the attempt said no change was needed but changed the tree, so it was read as a change".

- **`ps` works inside the macOS jail, so a check's process-table tests stop failing on every base (crew#1221).**
  `/bin/ps` is setuid root, and macOS refuses to exec a setuid binary inside a sandbox
  (`execvp() of '/bin/ps' failed: Operation not permitted`). Every `ps` call in a jailed check read empty, so crew's
  process-table tests (`bridge-reaper`, `stall-seat-liveness`, `integration/interactive-bridge-pool`) failed on base
  and head alike, and a power hand-off floor could not separate them (`base_red_unseparated`). The `sandbox-exec`
  profile (floor, worker and validator) now lets the literal `/bin/ps`, and nothing else, run outside the profile.
  `ps` writes only to its inherited stdout and runs no other program, so the write boundary is unchanged. Under
  `(allow default)` the jail could already read the process table.
- **Core's own git fixtures run in a fenced seat, so QE can run them.** On rig run acf30461 (core#1166) the QE
  reviewer could not run core's `deliver_lift` tests: the fixtures push to a bare remote they make, and the seat's
  push kill (`url.wicked-nopush://.pushInsteadOf`, in its `GIT_CONFIG_*` and its global gitconfig) refused all 21
  ("remote helper 'wicked-nopush' aborted session"). QE recorded INCONCLUSIVE and delivery was refused until the
  operator skipped QE. Each fixture's `git push` (`deliver_lift`, `repo`, `tests/deliver_refusal_gate.rs`) now runs
  without the inherited config entries and with an empty global config: the fence's own stated limit (a git whose
  environment is scrubbed), used only for the fixture's local remote. The seat fence itself is unchanged: a seat-wide
  "push into your own temp dir" allowance was reviewed and dropped, because a prefix rule cannot tell where a spelled
  path lands (`<tmp>/..`, a symlinked `tmp`).
- **Core's own floor re-runs only the failing tests (core#1198).** `.wicked/checks.json` declares
  `rerun.test = {"command": ["cargo", "test", "--locked", "--workspace", "--no-fail-fast", "--", "{names}", "--exact"], "by": "name"}`,
  so a failed `test` check is retried and compared on the base by the failing test names instead of the
  whole workspace suite. Needs an engine with core#1198: an older engine refuses the unknown key.
- **The judge before the floor says it is running.** On rig run 1d372696 the 1.5 min between the orchestrator's hand-off
  and the floor's start had no event: a distinct seat was judging the change. The judge now writes
  "judge: a distinct seat is reviewing the change before the checks run — N min" on the unit's stream as it starts
  and every 5 min.
- **A hand-off step reads "passed" when its unit counts, not when the next unit starts (wicked-core#1209).** The QE
  step read "running" through the whole deliver-gate wait. `power_gate::on_counted` marks a counted review, security
  or QE step passed at its gate.
- **The QE unit is told what the floor already proved.** On rig run 1d372696 the codex QE agent spent 6.4 min
  re-running a test file the floor had passed. A QE unit's dispatch now stamps `qe_floor_note`: the latest earlier
  floor that ran on the exact tree it starts on, each check and its outcome. Its prompt says to cite those results
  and run only what its scenario needs beyond them.
- **The creator floor runs a cargo workspace's affected tests first, chosen by the engine (core#1187).** Core has no
  build-guide `affected` piece, so the creator floor ran `cargo test --workspace` on every change (20 min of the core
  proof run's 68 min floor). For a `cargo test … --workspace` check at the creator floor, the engine now computes
  the affected set from the run's diff: cargo's package graph (`cargo metadata`, run like any check) plus the
  repo's code graph indexed at the run base. It takes the symbols the changed lines sit in and their blast radius
  (resolved edges, call sites estate matched only by name, and the lines that name a changed constant or type).
  It runs the tests that radius reaches, the touched files' own tests, the tests that name a touched file, and the
  integration tests of a reached binary. Its pass decides; its failure runs the check as declared, the same
  contract as a guide's `affected` piece (which still wins when the base has one). It widens to the full suite on
  shared infrastructure (a `Cargo.toml`, `Cargo.lock`, `build.rs`, `.cargo/`, a toolchain file, a crate root), on
  a deletion or rename, on a changed line outside every symbol the graph knows, on a data file no source names, on
  a path the base's `.wicked/affected.json` lists under `full`, without a graph indexed at the base, and when the
  selection would name no test. A radius past 3000 symbols runs every affected package whole. The selection and
  its reason ride the check on `repoChecksEvaluated` (`checks[].selection`). The creator's seat and the intake plan
  never narrow it. The verify floor still runs the declared suite. `wicked-core floor affected --repo <dir> --base
  <commit> --graph <db>` prints the selection for a tree.
- **Core's own suite no longer fails on a loaded host's clock (core#1194).** Inside the repo-checks floor, at host
  load 30-50, lib tests whose stand-in scripts must answer failed because they were bounded by production deadlines
  (the login and gateway runtime's 15 s, the hook relay's 60 s, a floor check's 60 s). Those stand-ins now get a
  600 s failure guard: a test `Runtime` that answers carries it, the floor fixtures declare it, and a production
  deadline reads it only under `cfg(test)`. Stand-ins that must stall keep their short deadlines, and waits on a
  child or a file wait on that condition. Release builds are unchanged.
- **A failed test check is retried and compared on the base for its failing tests only (core#1198).** Rig run
  ea73afc0 (a crew change to `routes.ts`) ran the whole suite three times per hand-off floor: the head (12 min),
  the identical retry (8–13 min) and the base (9 min), for 17–21 failing files out of 409. A repo now declares
  how to re-run a set of tests in `.wicked/checks.json`:
  `"rerun": {"test": {"command": [..., "{files}"], "by": "file", "root": "packages/crew"}}` (or `"{names}"` with
  `"by": "name"` for libtest's `--exact`), keyed by `test`, `test_targeted` or `cargo-test`, validated as strictly
  as `generated`. The failing set comes from the head's parsed `failureIds`. The exit codes still decide:
  - a failing-set run that fails stands (the retry denies; the base is red);
  - a failing-set retry that passes stands only when the head's own failure count matches the set (no unhandled
    error, no crashed test binary, no build error) and the retry shows each test passing. Otherwise the whole
    identical retry runs and decides;
  - a failing-set base run that passes stands only when it shows each selected test the base has passing (a
    file the change added is not on the base). Otherwise the whole base runs and decides. A cached whole base
    still answers a failing set.

  The base is compared test by test, so a base that is red only on tests the head passes no longer hides the
  head's own failures as `base_red_unseparated`. `"self_retry": true` marks a check that re-runs its own failures
  (crew's `test-related.mjs`): the engine skips its second retry and goes straight to the base comparison.
  Without a declaration nothing changes. `repoChecksEvaluated.checks[]` gains `retry`
  (`{durationMs, exitCode, timedOut, failureIds, scope, wholeBecause}`), `selfRetry`, and `scope` (`{by, ids}`)
  on a failing-set run (`reruns[]`, `base.run`).
- **Fixed: the deliver lift no longer misfiles a run's changelog entry under a just-cut release (core#1166).** A changelog that both main and the run changed now goes through the `[Unreleased]` resolver even when git merges it cleanly; git's result is kept only when the resolver refuses.
- **Live tool activity and the orchestrator's working notes (power mode, operator ask 2026-10-30).**
  - `toolActivity` frames are emitted live from a claude seat's stream: a `tool_use` starts a call and the
    `tool_result` that answers it finishes it. The shape is `{session, ord, attempt, at, id, state, kind, tool,
    target, ok, durationMs}`: `kind` is read / search / run / test / edit / write / skill / task / other, and `target`
    is a repo-relative path or a redacted command (at most 160 characters). Frames are capped at 24 per 2 s and 4000 per
    attempt, and every call shown starting is shown finishing. Rig run b6f7968b's 26 tool calls had all landed at the
    unit's end.
  - The power orchestrator now writes `APPROACH:` and `DECISION: … WHY: …` lines. The actor reads them off the live
    stream and emits `powerWorkingNotes {session, ord, attempt, turn, seat, at, approach, decisions[{text, why}]}`, each
    new note once. Crew writes them into the run's working document as `agent:<seat>`; they never steer.
  - The bus mirror adds `wicked.run.tool.started` / `wicked.run.tool.finished` and `wicked.run.notes.recorded`.

- **A search that excludes the worktrees is no longer refused as a read of them (core#1188).** On the J3 sweep a
  chat's first question about wicked-crew failed: Claude's `grep -r … --exclude-dir=wicked-worktrees .` was denied
  by `engine:filesystem-boundary-read` as a read of another run's worktree, so the answer was a refusal. The shell
  read scan split the option at `=` and judged its value as a path, and `<repo>/wicked-worktrees` is the worktrees
  listing. An exclusion option's attached value is no longer split out as a path, but only for the program that
  defines that option: `--exclude=`/`--exclude-dir=` for grep, `--exclude=` for tar, rsync and du, and
  `--ignore=`/`--ignore-dir=` for ag and ack. The whole word is still judged. `find`'s pattern predicates (`-name`,
  `-path`, `-regex` and their variants) are not reads either, except inside `-exec … ;`. Everything else is judged
  as before. That includes the spaced form (`grep --exclude-dir wicked-worktrees`), whose next word can be another
  option's argument or a file, and the same option word under another program (`curl -F --exclude=@file`).
- **The reuse set-aside no longer classifies the failure it is about to re-run (core#1191).** When a check that runs
  fresh after reused ones fails, the floor goes round again with nothing reused (core#1152), and that pass classifies
  the failure. The first pass used to classify it as well, running the base and the identical retry (whole suites)
  first. Rig run b6f7968b spent 2 h 27 min there before a fourth full `test` began. The set-aside is now decided at the
  first failed run, so each suite pass is paid once. Outcomes are unchanged: the pass without reuse decides, as before.
- **A running floor says which pass it is in, and its result counts every pass.** Rig run b6f7968b's verify floor
  ran the full suite on the change, the base and the change again, about three hours in all. All the while the unit's
  heartbeat read only "running the repository's own checks — N min", so studio showed no output for 95 minutes. Its
  creator floor's result read `test_targeted: exit 1 (1977.6s)` for 97 minutes of passes. The heartbeat now adds the
  pass in progress ("now `test` on the base (pass 2 of `test`), 31 min in"). `CheckRun::summary` and the floor's result
  line add the other passes ("; + re-run 1890.2s, base 1900.0s = 5767.8s over 3 passes"); a cached base is not counted.

- **Three load-sensitive engine tests no longer race a tight clock (power-speed).** These tests flaked inside the
  repo-checks floor at load 30+. Each flake sent a core floor into its retry and base path.
  - `a_backgrounded_writer_dies_with_the_seat_it_belongs_to`: the backgrounded writer records its pid, then waits for a
    release file instead of a 1 s sleep that a slow reap could outlast. Its stdio is detached from the seat's pipes, and
    the test waits for that pid to die (20 s guard), then releases it and asserts nothing was written.
  - The two council load-timeout tests: the dispatches that must answer (exit 0 or exit 1) run with a 60 s budget on
    the same seat-health record. Only the dispatch meant to time out keeps the 100 ms budget.
  - The power intake prompt now says `estimateMinutes` is the orchestrator's own build time, which is what the struggle
    signal measures (core#1179), not the hand-off.

- **The floor and power mode stop running suites twice (power-speed).** Both power proof runs (bc2366e1, b6f7968b)
  spent most of their time running test suites again.
  - **The retry comes before the base when nothing can be excluded.** When the floor can't exclude (exclusion is off,
    the shipped default, or there is no usable build guide), the deciding run is the head itself. Its identical retry
    (DES-FLOOR-V2 §4) now runs first. A pass decides alone (`passed on retry (flaky)`), and the base run, a whole suite
    the decision would never read, is skipped. A retry that fails is the decision's only retry, and the base runs as
    before, with the same outcome as the old order.
  - **The retry's label says how long it waited.** It used to measure after the retry ran, so a 30 s bound read
    "after waiting 1916s".
  - **A power run at high rigor or above runs the full suite at the creator floor too.** It uses the verify floor's
    exact command, so the verify floor reuses the result. Before, it ran a targeted pass at hand-off and then the full
    suite again at verify. On b6f7968b the targeted pass alone took 33 min. No floor is lowered: this only raises the
    creator stage to the set the verify floor already required.
  - **The orchestrator brief says the hand-off runs the repository's checks itself.** The orchestrator runs the tests
    that cover its change, not the whole suite. On b6f7968b its second turn spent 10 min on a full suite the hand-off
    then ran again.
- **The floor-dependent engine tests skip inside the repo-checks floor, so core's base is green under its own floor.**
  Five tests need the engine to arm its own floor sandbox (the power hand-off send-back pair, the two deliver-lift
  override tests and the mutating-check guard test). Inside the floor, macOS refuses a nested `sandbox_apply`, so they
  failed on every core floor, head and base alike. Each core floor then paid a full identical retry and a full base
  run, and escalated `base_red_unseparated`: rig run bc2366e1 spent 68 min of its 2 h on that (head 20, retry 25,
  base 19.5). They now skip with a stated reason through `skip_when_nested` / `nested_sandbox()`, as 30 other tests
  already do. They still run in CI and on a developer machine, where nothing is nested.

- The automatic creator-floor retry (core#651) no longer runs when no failing test is head-only (every failure is shared with the base or could not be separated from it), so the worker is never told to fix the base's failures; the floor escalates at once. A head-only regression keeps the retry (core#1113).
- **Power mode: "spread into another product" means past the planned scope (core#1174 follow-up).** The
  checkpoint pause fired on any diff spanning two products, so rig run b6f7968b (crew + its api-types, the intake's
  own scope) paused on its first turn end. The intake's product count is now the baseline (none, or zero, counts as
  one); only a diff spanning at least two products and more than the baseline pauses, and answering that pause moves
  the baseline to the spread the operator accepted.

- **Power mode: time against the estimate is the orchestrator's own (core#1174 follow-up).** The struggle signal
  measured wall time since the build started, so a long hand-off floor read as the orchestrator struggling: rig run
  bc2366e1 paused at its pre-hand-off checkpoint on "80 min against an estimate of 20 min" after a 10-minute build and
  a 70-minute floor. It now sums the orchestrator's turns (`power::orchestrator_minutes`); floors, reviewers and
  waits on a person are not counted.

- **Power mode (program DES-POWER-MODE).** `LaunchSpec.power` (core-ts `LaunchOptions.power`, static
  `Core.supportsPowerMode`) on a plan or preset launch with a repo:
  - **Intake.** The PA's scope step is also the run's QE plan: it runs garden's qe-risk-assessor and
    qe-test-strategist and answers one `RIGOR {…}` line after `SCOPE`. The band is the engine's intent score;
    the QE plan can only raise it (`atLeast`), keep `design` / `test_plan` phased, estimate, or require phased
    (`phased`, which turns the switch off and unavailable). The rigor record (`AgentSession.power.plan`:
    rigor, score, band, hand-off requirements, mandatory phases, floors) is emitted as `powerIntakePlanned`.
  - **Plan shape.** The launch drops `understand` / `test_plan` / `design` steps; the floor fill no longer adds the
    band's `test_plan` (the intake plan) or `design` (the distinct-seat hand-off review also judges the approach;
    the review is told so). A held rule that requires either still adds it.
  - **The orchestrator build.** The `build` unit runs as many turns of ONE seat session (the headless carrier
    resumes it) until the orchestrator writes `HANDOFF:`; each turn ends at a commit with `CHECKPOINT:`. The
    per-turn ceiling is unchanged. A checkpoint at every turn end, every new commit and every 15 min
    (`WICKED_POWER_TIMER_SECS`) re-scores the whole diff from the run's base (blast radius, sensitive areas,
    size, spread, new dependencies, reverts, time against the estimate, paths outside the intake scope),
    writes a rigor-history row (`rigorRescored`, also when nothing changed) and holds a raise for the next step
    boundary through the team re-score, so the plan grows. Lowering happens only at the pre-hand-off checkpoint,
    one band, from evidence, within the hand-off (the test set, never a reviewer), never below a floor. A
    two-band jump, a new destructive change, a new dependency in a sensitive area or struggle past its line
    pauses the session at its turn end until `Core.answer_power_pause` (continue at high rigor, continue,
    switch to phased, stop). Turns emit `powerTurnStarted` / `powerTurnCompleted`; checkpoints
    `powerCheckpointReached`.
  - **Hand-off.** The build's floor, the distinct-seat review, security at highest and QE acceptance run as
    planned with no human gate; a NOT-PASS (or a red floor that is not a red base) is sent back to the same
    orchestrator session as a `request_changes` answered by `engine:power-handoff`, up to 3 rounds, then the
    gate waits for the operator. Steps emit `powerHandoffStepped`. Deliver stays a human gate.
  - **Switch and raise.** `Core.set_power_mode` (On -> Off always; Off -> On when available) and
    `Core.raise_rigor` (never lower; the raise is a floor), each a history row; `powerToggled`.
  - **Outcome.** When the run ends, `power.outcome` records planned vs actual (rigor, score, estimate, minutes,
    turns, checkpoints, hand-off rounds, gates a person answered).
- **Operator messages reach a headless run.** Since C5 an inject to a run with no PTY returned OK and the engine
  dropped a broadcast with a log line (crew's working-document steers included). The engine now queues it: the
  next power turn, or the next unit its target seat runs, carries it as an operator context block
  (`workerMessageInjected` when delivered). An inject to an ended run is refused.
- **The `wicked.run.*` bus mirror (DES-PLUGIN-EVENTS §3.1).** With `WICKED_RUN_MIRROR=1` and a bus, the engine
  re-publishes a run's lifecycle and power events as 4-segment `wicked.run.<noun>.<verb>` rows (domain
  `wicked-core`, payload = the frame plus `runId`, the run log's `seq` and `at`, bulky output dropped,
  idempotency key `run:<run>:<seq>`).
- **A conflict in a declared generated file beside the changelog no longer strands delivery (core#1173).**
  On rig run 62c4f0ff, main moved mid-run (crew#1197) and the deliver lift conflicted in `CHANGELOG.md`
  and in crew's generated `tests/generated/api-sample.generated.test.ts`, so the run stranded. A repository
  can now declare its generated files in `.wicked/checks.json`:
  `"generated": [{"paths": ["path", "dir/**"], "command": ["npm", "run", "generate"]}]`. When every
  conflicted path of the lift is a changelog or a file the TIP declares as generated, the lift merges the
  changelog as before (core#1161), takes main's copy of each generated file, runs every declared command
  (in order, after the floor's dependency install) in the floor's sandbox on a guarded checkout of the
  lifted tree, and writes back what they produced for the declared paths. The lifted tree is then
  re-verified by the normal floor. An undeclared or other conflict still strands, and so does a declaration
  only the run's own tree carries. A generator that fails strands with its command, exit and output tail on
  the card. The floor's config parse validates `generated` strictly (repo-relative paths, a real command).

- **A failure the check's own retry cleared is flaky, not the change's (core#1172).** On rig run 62c4f0ff the
  fix floor's `test_targeted` failed; crew's `scripts/test-related.mjs` re-ran the deadline-failed files
  serially and only a base-shared test failed again, yet the gate said 4 tests failed "only with this change",
  all of which had passed on that retry. A check's output that carries a retry block (a
  `WICKED-RETRY … re-running …` line, in each stream it writes) now has its `failureIds` read from the final
  pass only: a stream that names a failure after its last such line counts only what follows it. Ids only the first pass named are
  `flakyIds` (new, additive on the `repoChecksEvaluated` wire), named on the gate as "flaky (passed on retry),
  not counted as this change's" and kept out of the HEAD-ONLY list. A stream without the line, or a final
  pass that names nothing, is read whole as before. The verdict is unchanged: no outcome reads the ids.

- **The verify floor stands on a fix-floor override on the same tree (core#1168).** On rig run 24103407 the
  operator overrode the fix floor (base-red tests), and the verify floor then reused exactly those failing
  checks on the unchanged tree and base, yet opened a second `floor_failed` escalation for the same result.
  Now a verify floor whose failing checks were ALL reused from a creator floor the operator overrode (same
  unit, same tree, same base; the reuse not set aside) carries that override instead of asking again. It
  is labelled "override carried from fix (unit N), same tree" on the gate's receipt (an operator judgment
  whose `floorOverride.carriedFrom` names the original result), on the run's contract and on the delivery,
  and it is keyed as the verify result, so the deliver phase stands on it as on any verify override. A
  failing check that ran fresh at verify, another tree or base, or a voided reuse still escalates.
  `FloorOverride` gains `carriedFrom` (additive, absent on an override given at its own gate).

- **The deliver refusal gate says why a changed tree needs a new override (core#1114).** When deliver's own
  re-verify fails on a tree the lift changed, and the run recorded a floor override on a different tree,
  the prompt now says, in one sentence before the options, that the tree changed since the floor was
  overridden (naming both short trees) and that the earlier override covered the previous tree only; the
  approve option says it re-runs the checks on this same tree. The operator-judgment offer clause is
  unchanged and still right before "or reject". Every other deliver refusal prompt is unchanged.

- **On a re-used QE run, the latest attempt's reviewer verdict is the one delivery reads (core#1162).** On
  rig run 115fabdb, verify attempt 1 resumed QE run 4ad3ef0b on the same tree. The isolated reviewer
  (pi) ended its reply on `VERDICT: PASS`, but it recorded no verdict in the ledger ("the engine binds
  this verdict"). The newest verdict on the QE run was still attempt 0's FAIL, so the engine reported
  "the newest verdict … was not recorded by the isolated reviewer session", and crew's delivery check
  refused on that stale FAIL until the operator skipped QE. Now, when the reviewer's reply ENDS on a
  ledger verdict (its last line, not quoted and not in a code fence) and no verdict on the QE run carries
  its session nonce, the engine records the reply's verdict itself as canonical JSON. When the reviewer
  did record it, but an earlier verdict is dated at or after it (a skewed seat clock), the engine
  re-states it. The record is stamped with the nonce, the crew run, the reviewer's seat
  and `recorded_by: wicked-core`, and it is dated after every verdict already on the QE run, so an
  earlier attempt's verdict never outranks it, both by time and as text. Before the verdict, the
  engine writes the ledger's `index-drift.json` (and refuses one that is not a plain file), so
  wicked-ledger rebuilds its SQLite index on its next open. The binding then runs as before. A PASS
  after an earlier FAIL is bound and delivers, and a FAIL after an earlier PASS is bound and refuses.
  When binding still fails, the reason names the newest verdict (its id, verdict and time) and who
  recorded it: another review session, or a writer outside every review session.

- **A release cut no longer strands in-flight runs that added a changelog entry (core#1161).** On rig run
  115fabdb the deliver lift refused `CHANGELOG.md`: the run had added a `### Fixed` entry under
  `## [Unreleased]`, and main had meanwhile cut a release (`[Unreleased]` became `[0.16.7]`, link-refs
  were added). The lift used to resolve a changelog conflict only when both sides were identical outside
  `[Unreleased]`, so every release cut stranded every run that added a changelog line, and the operator
  had to rebase by hand. Now, when every conflicted path is a changelog (`CHANGELOG.md` or `CHANGES.md`,
  any case, at any depth), the lift resolves it the way a person would: main's copy is kept as it is, and
  the run's new `[Unreleased]` entries are placed under main's current `## [Unreleased]` heading, each in
  the `### …` subsection it was written under (a missing subsection is added; an entry main already has
  is kept once). The lifted tree is then re-verified by the floor and delivered as before, and the
  `deliverLiftEvaluated` note says the changelog was resolved. The resolution is refused, and the
  recoverable `LIFT-CONFLICT` card stands as before, when any other path conflicts, when the run changed
  the changelog outside `[Unreleased]` in a way main did not, when it rewrote or removed an
  `[Unreleased]` line, or when main's copy has no `[Unreleased]` heading. The lift no longer needs
  `git merge-file --union` (git 2.43).

- **A step whose only other seat monitored it still gets a judge (crew#972).** On rig run 115fabdb
  (wicked-crew) the review and security gates held `judge_unavailable`, and the operator had to judge
  them, although codex and pi were signed in. The judge's rotation dropped every team monitor that
  raised a finding on the step (DES-TEAMING-001 §6.2), unconditionally. With claude the validator's
  author and the creator, the step's own seat out and copilot benched for quota, the one seat left was
  the monitor. After the stall reassign codex -> pi on the review, codex had become that monitor.
  Run c5320434 (wicked-core) held its first verify gate the same way. Now the monitors are excluded
  only while a judge distinct from them and from the work's creators remains. Otherwise a monitor may
  judge, disclosed in the run's output and labelled on the gate, its receipt and the delivery as
  `judge: <seat> (team-monitor fallback; …)`. Monitors are re-admitted before creators are (core#954).
  The re-judge readiness (`rejudge_seats`) follows the same order. The bus path is unchanged.
- **A JS run's seats find the worktree's dependencies installed, for the platform they run on (core#1155).**
  On rig run 115fabdb (wicked-crew) no seat could run the repository's tests: the verify evaluator's
  `vitest`, `tsc` and `eslint` exited 127, the isolated QE reviewer recorded INCONCLUSIVE, and delivery
  was refused. Since core#1144 the creator floor installs in its own clean checkout, never in the run's
  worktree. A container seat cannot install there (its only egress is the gateway's CONNECT allowlist,
  which named no npm registry, so `npm ci` saw its TLS handshake cut), and a read-only seat may not
  install at all. Before core#1144 the floor installed into the worktree for the host, whose native
  bindings a Linux seat cannot load (`rolldown native binding is missing`, run d3a380b0). Now, before a
  seat's turn on a worktree with a root `package.json` and `package-lock.json`, the engine runs `npm ci
  --ignore-scripts --no-audit --no-fund` in the worktree, under the floor's own sandbox and isolated
  homes, and adds `--os=linux --cpu=<host arch> --libc=glibc` when seats run in containers. A marker in
  `node_modules/` names the platform and the lockfile's digest, so later units install nothing until the
  lockfile, the platform or the tree changes (a seat's own `npm ci` removes it). The seat is told its
  dependencies are in place and not to reinstall. The install heartbeats like the floor, so the stall
  watchdog never reads a slow install as a wedged seat. Nothing is installed when a `node_modules/` (at
  the root or beside any tracked `package.json`) is not git-ignored, holds a tracked file or is a link,
  for pnpm/yarn lockfiles, for the pre-build scope unit, without the run's pinned git dir, or when the
  floor's sandbox cannot arm; the unit's stream says which. Every git command goes through the pinned git
  dir and runs no hook or filter. The tree is snapshotted (content and modes) before and after: the
  executable bit npm sets on a linked package's tracked bin is put back on the file and named on the
  stream; any other change is reported, never repaired by a checkout. A floor running in the live
  worktree treats an install made for another platform as a gap and installs for the host.

- **A failed floor's gate keeps the operator's judgment when QE has no bound verdict, and a no-change floor
  fix keeps the QE record (core#1153).** On rig run c5320434 (wicked-core, red base) the verify gate offered
  no "approve as your own judgment" because the isolated QE reviewer's verdict could not be bound, so the
  only ways on were a skip or a full verify re-run: two extra ~37-min floors after every failure was
  base-shared. A QE layer with no bound verdict (outcome `invalid`, no verdict: none recorded, no VERDICT
  line, a stale record) is no FAIL of the work, so it now sits behind a failed floor like an INCONCLUSIVE
  record: the judgment is offered, labelled "floor overridden by operator", and QE acceptance stays
  required at delivery, where the operator can skip it with a reason. The gate names it ("QE acceptance
  has no bound verdict"). A real FAIL still withholds the judgment, and the gate now says why ("Your own
  judgment is not offered while the QE reviewer's FAIL stands on this step"). A floor fix that made no
  edit (`NO CHANGE NEEDED`, the same tree) keeps the QE record the review took on that tree instead of
  marking it stale; a fix that changed the tree still invalidates it.

- **Verify reuses the fix floor's checks in any order (core#1152).** core#1145's reuse was suffix-only:
  no check could run fresh after a reused one. wicked-core's own verify-only core-ts checks run after
  `test`, so its verify floor reused nothing. On rig run c5320434 that meant three verify floors of
  36.5-38.5 min on the tree the fix floor had already checked. The verify floor now reuses every check
  the creator floor's record stands for, wherever it sits, and runs only the rest. Two direct guards
  replace the suffix rule. (1) The reused results stand for the tree the creator floor ran on, so once
  checks ran fresh beside them the checkout must still hold exactly that tree, after every check and at
  the end. If it does not, the reused results are void and the floor fails, naming the fresh checks.
  (2) A check that runs fresh after reused ones and fails (not on a timeout) may have needed something a
  reused check leaves in the checkout, such as an emitted `dist/` an `e2e` reads. The floor then runs
  every check again from the first one with nothing reused, which is the floor as it ran before reuse
  existed, and says so ("checks reused from fix (…) were set aside: …"). The floor note and log now
  also list the fresh checks ("checks reused from fix (unit 4, attempt 1): … not run again here; ran
  fresh here: …"), and `repoChecksEvaluated` carries `reusedFrom` (absent when nothing was reused,
  crew#1180). The other #1145 guards are unchanged: no record from a floor whose check changed its
  checkout, none from a check resumed after a daemon restart, and a non-publishing creator floor clears
  the earlier record.

- **Verify reuses the fix floor's checks on the same tree and base (core#1144).** The verify floor re-ran
  the whole repository floor on the tree the fix floor had just checked: on rig run 85ddad0d that was 47
  min for the same two base-red failures, and on d3a380b0 it was 25 min, with 4 load flakes called
  "head-only" that had passed on that exact tree at fix. The creator (fix) floor now runs on a clean
  checkout of the tree the seat left, as the verify floor does. When that checkout cannot be made it runs
  in the live worktree as before, and nothing reuses it. A finished clean-checkout creator floor leaves
  the checks it ran itself in the run's floor log store, which is outside every sandbox write root. It
  leaves nothing when it ran from a re-run, with waived checks, or with a check that changed the
  checkout (even one a later check restored), and never includes a check resumed from an interrupted
  floor's journal. Such a creator floor removes any earlier record for that tree and base instead. The
  verify floor on the same tree, against the same base, under the same boundary posture and exclusion
  switch, reuses a check from that record only when the directory, name, argv and bound are identical
  and it finished there as the declared command with its logs whole. The guide's `affected` subset, a
  timeout, a check that could not run and `install` are never reused. Reuse is suffix-only: no check
  runs fresh after a reused one, so nothing that runs can need a file a reused check would have left.
  On core that reuses `test` after the verify-only builds, and on crew everything after `install`. A
  repo whose verify-only `e2e` runs last reuses nothing. Verify says so on the gate's floor note
  ("checks reused from fix (unit 4, attempt 2): test ran there …") and in the floor log, and records
  `RepoChecksReport.reusedFrom`. The creator floor's override now carries its key. Its check-set digest
  carries the creator stage, so deliver never stands on it. A reused failure still opens the verify
  gate for the operator's judgment. Each creator floor now builds on a fresh checkout, so a JS repo
  also runs its `install` there.
- **The floor cache keeps a free-disk floor on its volume (core#1138).** The rig's floor cache reached
  25 GB, inside its 40 GB total cap, on a volume 95% full (23 GB free). The cap pass before every floor
  now holds the cache to the smaller of that cap and what keeps the larger of 15% of the cache's volume
  and 20 GB free (`WICKED_REPO_CHECKS_FREE_FLOOR_PCT`, `WICKED_REPO_CHECKS_FREE_FLOOR_GB`; both `0`
  turns it off). Below the floor it takes the least recently used leaves no floor holds until a fresh
  reading of the volume shows the floor is back (a leaf's apparent bytes overstate what it gives back:
  cargo hard-links its outputs), through the same exclusive-lock eviction, so a leased leaf and anything outside the cache
  root are never touched; the floor's own leaf is never cleaned for it. A shortfall left once only
  held leaves remain is logged, and `Core.floorCacheUsage()` gains `freeDisk` (`floorBytes`,
  `freeBytes`, `effectiveCapBytes`, `shortfallBytes`, and a `note` naming the floor cache) for crew's
  disk row.
- **New built-in workflow `analyze`: a read-only, cited answer to a question about the code (crew#1157).**
  One `understand` step, `answer` (`src/presets/analyze.json`), on the `wicked-garden-search` skill behind
  the unconditional turn gate (approve ends it; a send-back is the follow-up question). It grounds in the
  estate graph through the read-only shim (SearchEntity, BlastRadius, Lineage, RankHotspots, path,
  knowledge.recall), reads every file it cites, cites each claim as file:line, symbol or graph path, and
  names a repository with no bound graph as not indexed, with the "Index this repository" offer. It can
  never write: the step is neutral and `executes_code: false`, so its write posture is read-only on a bound
  or unbound run; there is no creator (no PA scope step, no deliver), no pin and no QE acceptance. Pinned
  by `catalog::tests::analyze_is_one_read_only_cited_answer_step_that_can_never_write` (every write tool and
  shell write refused, reads allowed) and `presets::analyze_launches_one_read_only_answer_unit_on_one_seat`.
  crew runs each turn of an analysis chat as this step (`POST /chats {workflow: "analyze"}`).
- **A review is no longer refused as a self-review of work its seat never built (PRODUCT-WORKS J6, plain
  PR).** Rig run 9bd0f728: claude built the MCP server, and every codex review of it was denied
  `same_seat_evaluator` ("unit 8 checks work built on `codex`"; studio: "Codex built this work"). Codex
  was an "author" twice over, and neither produced the tree. (1) A GUARDED read step (a recon stage, a
  neutral role, no code, `worktree_guarded`, the floor-added `architecture` recon here) authors nothing,
  like a team member's read step: the guard holds it to the tree, so its seat is never stamped. A guarded
  step whose edit was kept (no restore) still authors. (2) A dispatch that makes a seat a NEW author now
  records the tree its attempt starts on (`WorkUnit.author_probe`); a WORKER failure (codex's 3-second
  exit on the build) that leaves the tree exactly as it found it takes that seat back out of
  `authored_by`/`authored_binaries`, first thing on the failed-step path (before triage, a refusal gate
  or the failover can re-dispatch). A unit with no baseline gets a pinned snapshot of its own. A tree
  that moved, or cannot be read, keeps the stamp (fail toward "authored"). A guarded step whose edit
  stays in the tree (no restore) is stamped an author at the fold, before a reassign can replace its
  seat. Tests: `a_guarded_read_step_is_not_an_author_of_the_work_j6`,
  `an_unproductive_author_is_retracted_only_on_its_own_unchanged_attempt`,
  `a_worker_failure_that_changed_nothing_is_not_an_author_j6` (real git tree, both outcomes).
- **A read-only `cd <read root> && ls && sed -n 1,40p FILE` is a read, not a boundary write (PRODUCT-WORKS
  J6).** Rig run 6f11390c's design step read a skill that way and was denied "Bash `cd` leaves the unit
  boundary … (write)": the `cd`-escape check counted every `sed` as write-capable, so the `cd` into the
  skills snapshot (a read root) was judged as a write destination. `sed` is write-capable there unless
  every argument is a plain word, every option is a known read-only one (short-option clusters parsed:
  an `i` or `f` anywhere, or an unknown option, fails closed; `-e` takes the cluster's rest or the next
  word as a script) and every script is print-only (`w`, `s///w`, `e`, `r`, braces, or a regex address
  holding a backslash fail closed). Test:
  `a_cd_into_a_read_root_then_a_print_only_sed_is_a_read_not_a_boundary_write` (fatal-path reproduction,
  outside the system temp) and `sed_may_write_reads_print_only_scripts_and_fails_toward_writing`.

- **Gates no longer strand good runs on QE results that could not run, on one refused tool call, or on
  base-red failures (j4-gates, plain PR).** Three bricks from the test rig's batch 2 (runs 64f05d3d,
  29bcace4, 1940f173):
  - *An inconclusive QE result is not a FAIL.* When the isolated QE reviewer records a non-PASS and says
    it could not run its checks (a `QE-INCONCLUSIVE: <what, why>` line, which the reviewer brief now asks
    for, or garden's own `reason: inconclusive …` lead), the record is `inconclusive` and names what could
    not run. Its denial (`qe_inconclusive`, class `judge_unavailable`) never outranks another layer and no
    longer removes "approve as your own judgment" from a failed floor's gate. That judgment still answers
    the floor only: QE acceptance stays required at delivery. Alone, its gate's approve is the operator's
    judgment, labelled as for `qe_reviewer_unavailable`.
  - *The operator can skip QE acceptance at a gate, with a reason* (new action `skip_qe`, `HumanDecision::
    SkipQe`; wicked-core-ts `confirmGate` takes it with the reason in `amend`). The run's QE decision
    becomes `skipped` by the operator ("QE acceptance skipped by operator: <reason>"), labelled on the
    run, every later gate and the delivery, exactly as a launch skip. It answers the gate before the
    deliver step (approve), the escalation gate of a unit only QE denied (the unit counts), and a failed
    floor's gate with QE behind it (the QE layers drop and the gate re-opens on the floor alone). A real
    QE FAIL behind a floor still refuses the floor override until then (deny-dominates).
  - *A refused boundary write beside a failed floor is reported beside it, not instead of it.* A blocked
    filesystem-boundary write (the call never ran) is now disclosed, not a denial, when the unit's
    repository checks RAN, failed as well as passed (it was only on a pass, core#716). A floor that
    denied names the gate even when a hook also denied (`floor_failed`, not `boundary_deny`), and each
    other layer behind it is its own `also: …` line in the prompt.
  - *The worker is told which tests it broke* (core#1113). A failed floor's denial names its HEAD-ONLY
    failing tests (head minus base, from the floor's structured failure ids), or says every failure also
    fails on the base. The automatic floor round's note names those tests, or, when every failure is
    base-red, asks for NO CHANGE NEEDED instead of a fix; and the substance floor accepts a reply that
    changed nothing when the unit's floor showed only base failures. "Every failure is the base's" is
    said only when each denying check's deciding run exited and named its failures; a run that timed out
    or crashed after printing some names is never read as all base-red.

- **A daemon restart no longer re-plans a run or throws away its in-flight floor (J4 brick, plain PR).** On the
  test rig each restart under run 29bcace4 orphaned a 45-50 min repo-checks floor, and the first one also
  re-planned the run. The resume applied a diff re-score that was held for the next step boundary, so it
  inserted a step before the fix that had already run, and parked a plan gate. Two changes:
  - A resume of an orphaned `executing` run whose cursor unit was dispatched and never folded is not a step
    boundary. Any held plan revision (a floor-raising diff re-score, the PA's or a human's held steps) stays
    held and applies after that unit folds, where it would have applied without the restart.
  - The floor keeps a journal in the run's log store (`floor-journal-u<ord>.json`, outside every sandbox
    write root). Each finished check's result is written as soon as it finishes, and the journal is removed
    when the floor ends, so only a floor the process died in leaves one. The unit's next floor reuses the
    checks that had finished, but only on the same tree, base and check set (`FloorKey`, core#1115), the same
    exclusion switch and the same engine policy, and only while their log blobs (the decision's own included)
    are still present. `install` always runs again, since a fresh guarded checkout has none of its output. On
    a guarded checkout a check is journaled only while the checkout still holds the guarded tree, so a pass
    that ran on content a check changed is never reused. It runs
    only the checks that had not finished (the base side of a re-run check still comes from the run's base
    cache). On any other tree or check set it runs every check again. Either way the new `floorResumed`
    event and the gate's `floorNote` say what happened. An operator's floor re-run never reads or writes a
    journal. The creator floor, the verify floor and the deliver re-verify are all journaled. The
    re-dispatched step's seat still runs again before its floor, and when that changes the tree, the floor
    restarts and says so.

- **The core suite passes inside the repo-checks floor's sandbox (plain PR).** The rig's base was red
  with 39 failures that are green on CI. macOS refuses a nested `sandbox_apply` (exit 71), yet the
  engine treated `sandbox-exec` on `PATH` as a working sandbox: it is now probed once per process by
  running a trivial command under it, and when it cannot be applied detection takes the existing
  no-sandbox path (`BestEffort`, empty wrapper) rather than claiming `Sandboxed`. `bwrap` and
  `firejail` detection is unchanged. The two `outstanding_work` process-table tests and
  `sign_out_ends_a_still_running_host_login…` skip with a stated reason when `ps` (setuid) is refused
  with EPERM; production behaviour (`None` for an unreadable table) is unchanged. The host login
  script's `mktemp -d` now honours `TMPDIR` (it ignored it on macOS and wrote outside the write roots).
  An in-memory store (`:memory:`) no longer creates a `:memory:.events/` directory: it fans events out
  live and records none (`event_log::log_root_for`).
  Tests that need the engine's own sandbox (or a child the floor's profile cannot host unwrapped — the
  tool-child kill/cancel suite, wrapped-seat, gateway and seat-login process tests, and the repo-checks
  floor tests) skip with a stated reason when `validator::nested_sandbox()` (`sandbox-exec` on `PATH` but
  not applicable); outside a nested sandbox nothing changes.

- **The floor's copies of a repo behave like a real checkout (PRODUCT-WORKS J4/J5).** The base, verify and
  deliver copies are written with git's own working-tree conversion (`cat-file --batch --filters`, under the
  exported tree's own `.gitattributes` and the source's `core.autocrlf`/`eol`), so a `.cmd` file stored LF under
  `*.cmd text eol=crlf` keeps CRLF in all three; before, the raw blob lost it. The conversion runs against a
  private repository that carries no `filter.*` driver, so no smudge/process driver or hook runs during export,
  as before. On a git without `--attr-source` (older than 2.40) the copies fall back to the raw blobs, with
  a warning, rather than fail every export. The guarded checkout's integrity re-check (`hold_to`) now
  compares against the length and sha256 of the bytes the export wrote. The base export is also its own git repository (a private `.git`: HEAD the base
  commit, its own index, the source objects as a read-only alternate, an empty hooks dir) that every base check
  finds by discovery, under a `GIT_CEILING_DIRECTORIES` at the export's parent, so `git grep` and other git
  calls in a base check see the base and never the head worktree's index or untracked `tmp/`, while a check's
  own fixture repository (`git init <dir>`) stays its own. Git configuration handed down through the
  environment (`GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS`) never reaches the export. A tree entry named
  `.git`, or an NTFS alias of it (`git~1`, trailing dots or spaces), is refused. The
  internal base-cache policy version is bumped (13), so cached base results from older engines re-run.

- **A container runtime blip is an infrastructure fault, never a seat failure (PRODUCT-WORKS J4, plain PR).**
  On the test rig Rancher Desktop restarted mid-run. Docker was gone for about ten minutes, and claude and
  then copilot each "failed" the unit with `container_runtime_down`. The failover ladder counted both, and
  the run parked at a dead-seat card that offered only a quota-benched seat. Now a seat-container unit that
  fails is read against a fresh runtime probe (the cached answer outlives a restart). While the runtime is
  down the runner waits with backoff (2 s doubling to 30 s) within a bounded window (`WICKED_RUNTIME_WAIT_SECS`,
  default 180), then re-runs the unit on the same seat once the runtime answers. Each step is on the wire as
  the new additive `containerRuntimeWait {session, ord, attempt, cli, phase: waiting|recovered|unavailable,
  waitedSecs, windowSecs}` frame. When the window runs out, the unit stops at a `failure` gate that names
  the container runtime (`stepFailed.failureKind: environmentRefused`, so a skin offers no reassign), and
  Approve retries on the same seat. The seat is never benched, struck, failed over or counted in the unit's
  `worker_failed_clis` for it. An autonomous run fails as before.
- **A CHANGELOG-only lift conflict no longer fails the delivery (J4 brick, plain PR).** On the test rig run
  f3d30829 failed at deliver because core's main had moved its `CHANGELOG.md` `[Unreleased]` section while the
  run added its own line there. The engine's pre-deliver lift (`src/deliver_lift.rs`) refused on ANY
  `git merge-tree` conflict, so crew's own CHANGELOG union merge (crew#418) never ran. The lift now does that
  union itself. When every conflicted path is a `CHANGELOG.md` and the two sides differ only inside its
  `## [Unreleased]` section (the same guard as crew's deliver script), it keeps both sides' lines
  (`git merge-file --union`, no markers), lifts the work, and says so in `deliverLiftEvaluated.note`. The
  lifted tree is then re-verified like any other lift. Every other conflict still strands the delivery as
  `LIFT-CONFLICT`, with the worktree left as verified: a conflict in any other file, any structural conflict
  git reports (a directory-rename split carries no staged entry, so git's conflict messages are read too), a changelog that differs
  outside `[Unreleased]`, or a changelog that one side added or deleted. The refusal text now names the real
  recovery ("deliver it again from the run's delivery card") instead of an approve that has no gate.

- **The repo-checks floor cache is capped as a whole and dropped at a run's end (#1122, plain PR).** On the
  test rig one wicked-core run's floor cache (`<worker home>/repo-checks`, the head and base cargo targets)
  reached 17.7 GB. That was under the 20 GB per-repository cap, and nothing capped the cache across
  repositories, so the host disk reached 96% and the daemon died on ENOSPC. The cap pass that runs before
  every floor now also enforces a total cap over every repository (`WICKED_REPO_CHECKS_TOTAL_CAP_GB`,
  default 40). The least recently used run leaves of any repository go first, and a leaf a floor holds is
  never taken. The same pass removes a leaf no floor has used for 7 days (the floor log store's TTL). A
  terminal run's floor cache is now also dropped by its workdir, which covers runs with no registered
  repository, which the worktree reap never reached. A new static `Core.floorCacheUsage()` in
  wicked-core-ts reports the cache's path, its size by repository, its caps and the floor log store, for
  crew's diagnostics. Sharing one build cache across a run's copies is tracked separately: it would weaken
  the isolation between copies (#1123).

- **`floor probe` writes the guide back as it was written (plain PR).** The probe re-serializes the whole
  guide to record `verified`, and every defaulted field came back even where the author left it out: a
  gate gained `failedExit: []` (refused by the guide's own schema, `minItems: 1`), and `stage: []`,
  `invalidatedBy: []`, `probes: {}` and a blocks-only parser's `failed: []` appeared on every check.
  Those fields are now skipped when empty, so the written-back guide re-parses to the same guide and
  stays schema-valid. Found producing the wicked-garden and wicked-crew build guides.

- **A quota bench expires: the seat is re-probed and comes back (PRODUCT-WORKS J4, plain PR).** A seat
  benched for a run (`session.benched_seats`) stayed benched until the run ended. On the test rig copilot
  was benched for quota (429) on 10-24 and never re-checked; 27 hours later every review in that run still
  had no distinct judge, and the operator judged instead. Sign-in, a missing binary and a host-forced
  approval policy do not change mid-run, and those benches keep their meaning. A quota-class bench
  (`quota_exhausted`, which covers rate and usage limits) now carries `benched_until` (unix millis): the
  provider's reset time when the refusal stated one (`Retry-After`, "try again in 20 minutes", "resets at
  <time>", bounded to one minute .. seven days), else a backoff of 15, then 30, then 60 minutes
  (`strikes`). Once it is due, the seat answers one cheap call before it is seated again: the judge's own
  ungoverned one-shot carrier, with no workdir, asked for the single word READY. The worker thread runs that
  re-probe before the unit's judge reads the bench, so a gate whose only distinct judge was benched picks
  the returned seat; until it answers, routing never hands it work and no judge draws it. A seat that does
  not answer is re-benched with the next backoff (or the reset time it now states). A re-judge counts a
  due seat as a candidate, since its attempt re-probes it. A quota bench persisted before this change (no
  `benched_until`) is due at once, so a run parked on one recovers on its next attempt. Wire: `seatBenched`
  gains `benchedUntilMs` (`null` for a bench that never lifts by itself) and `source: "reprobe"`; the new
  `seatBenchLifted {session, ord, cli, reason}` says a seat is back. `UnitEvidence.bench_reprobes` and
  `JudgeRefusal.reset_at` are additive and absent when empty.

- **Deliver honors the operator's floor override on the same tree (pipeline-blocker plain PR,
  operator-approved).** A run whose base was already red could not deliver: the operator overrode the
  failed floor at every gate ("floor overridden by operator"), but the deliver phase skipped its re-verify
  only for a tree whose checks had PASSED, so it re-ran the full suites on the unchanged tree, got the same
  unseparable base red, and refused ("Nothing was pushed"), with only "Deliver again" on the card. Now the
  ordinary guarded floor (a clean checkout of the tree, as deliver's own) records its exact identity
  (`RepoChecksReport.key`: the tree the checks ran on, the base they were measured against, and a digest of
  the stage, package dir and check set; never an operator's re-run, waived checks or a live-worktree floor),
  the operator's override carries that key (`floorOverride.key`), and the deliver lift stands on an
  override, without running the checks, only when the tree that ships, its base and the check set it
  detects are all identical, and the live worktree has not moved meanwhile. It says so on the unit's output
  ("checks reused from verify: same tree …"), never records the tree as verified, and the delivery receipt
  carries the override's label and rationale as before. Anything different (a lift onto a moved tip, an
  edit, another check set) re-verifies as before. When that re-verify fails, the deliver
  refusal gate now offers "Approve as your own judgment" for exactly that failed result; it is recorded
  keyed and the deliver phase re-runs, standing on it only while the tree, base and checks are unchanged.
  Verify reuses the fix floor's checks on the same tree (core#1144, above); deliver's reuse is as here. The guarded
  verify floor's override now also names its tree (it was `null`).
### Fixed

- **Anthropic usage exhaustion (core#1069).** Anthropic's "out of extra usage" refusal benches the seat as out of quota.
- Stabilize the queued-seat timing test under CI runner load (#1126).
- **An honest "no change" answer to a red floor is accepted, and the automatic round says how to give it
  (core#1142).** On rig run 85ddad0d the creator's automatic floor round named three load flakes in
  another crate as "THIS change's" and said "fix those". The worker correctly changed nothing and said
  why, but it did not open a line with `NO CHANGE NEEDED`, so the substance floor refused it. The run
  parked at a card with no approve, and the floor re-ran for 42 min on the unchanged tree. Now:
  - `NO CHANGE NEEDED` is read anywhere in a line, in any case, as whole words ("The failures are not
    caused by this change — no change needed"). It is not read when the words just before it negate it
    or make it conditional (`cannot`, `couldn't`, `not`, `if`, `unless`, `would`, …), when its sentence
    quotes it as an instruction (`reply with`), when something other than a separator or a reason
    (`because`, `since`) follows it (`NO CHANGE NEEDED would be false: …`, `… NEEDED? No: …`), or when it
    is fused into a longer word.
  - When the unit's own floor already ran, FAILED and named its failing tests, a worded reply that leaves
    the tree unchanged is a no-change answer even without the marker (core#1113 did this for an
    all-base-red floor only). A reply that names the marker only to negate or quote it is not one. The
    floor's carried verdict then opens the floor's own escalation, where the operator can approve as their
    own judgment, with no re-run.
  - An all-base-red floor takes no automatic round: there is nothing to fix, so the escalation opens at
    once.
  - The head-only round's note says the failures "may be" the change's. It tells the worker to fix the
    ones its change caused, and to change nothing and say NO CHANGE NEEDED with the reason when a failure
    is outside its change or load-sensitive. The fallback note says the same.
- **A Finder-opened state home no longer refuses every worker launch.** Opening `~/.wicked-crew` in
  macOS Finder creates `.DS_Store`, and the state-home check then refused the launch with
  `state-home.unregistered … .DS_Store …`. OS metadata — `.DS_Store`, `._*` (AppleDouble),
  `.Spotlight-V100`, `.Trashes`, `.fseventsd`, `Thumbs.db`, `desktop.ini`, `Icon\r`, one data list
  (`OS_METADATA_PATTERNS`) — is now ignored by the survey, the intake fence and the launch-time admission
  at the state home, the skills root and the read slot. It stays outside the worker Read fence: static
  deny rules cover each name at those three levels and at any depth below the read slot. Any other
  unknown entry still refuses. wicked-crew mirrors the list (crew-statehome-os-metadata); both ship in the
  next release.

- **The judge pool no longer says a reviewer "built this work" (core#1143).** At rig run 85ddad0d's review
  gate the judge-unavailable card read "Codex (built this work)" while Claude built the fix. Codex was the
  review's own seat. The run's authorship record was right (core#1135); the pool labelled the judged
  unit's own seat "built this work" whatever its role. Excluding that seat stays correct (a seat never
  judges its own output), and the reason now matches the record. A building unit's seat (Creator, or a
  Build/Recon author) "built this work". An evaluator's seat "wrote this review, so it never judges its own
  verdict". Any other step's seat "ran this step, so it never judges its own output". A seat recorded in
  the unit's `authored_by` still "built this work".
- **The repo-checks floor decides by exit codes and interprets a per-repo build guide; no runner knowledge
  in the engine (DES-FLOOR-V2 + DES-BUILD-GUIDE, pipeline-blocker plain PR, operator-approved).** core#1060
  spent 21 review rounds patching a parser of the head's test output, and #1066's first 14 rounds hardcoded
  runner rules (libtest and pytest parsing, allowlists, rootdir and config rules) one finding at a time. The
  floor now trusts the base tree and the exit codes of the processes it launches, and every runner fact is
  DATA: `.wicked/build-guide.json` (contract v1, `schemas/build-guide.v1.json`), read from the BASE tree only
  (a head edit to the guide never applies to its own run). When the base carries a guide, its checks for the
  stage (`stage`; both when absent) ARE the floor's checks for the directories they cover (their `cwd`s, at any
  stage): there their argv, cwd and stage replace detection (a build, lint or install step is a check of the
  guide; `.wicked/checks.json`'s `timeout_s` still bounds them), while a detected package no guide check covers
  keeps its detected checks, exit codes only; detection is the whole floor with no guide or one that does not
  parse — and a guide is checked on load (every `run` non-empty, `stage` values `creator` / `verify`, a test
  check naming its `failedExit`, never `0`; a `cwd` inside the repo; `{ids:re|}` neither among the per-id
  tokens nor beside `{q}`). The base is exported from its raw blobs (no index, so no repository hook; no
  checkout, so no filter driver) for the floor and the probe alike; a base test confirmed "alone" must exit
  NONZERO; the JUnit reader is a real XML parser (`roxmltree`: CDATA, `<system-out>`, nested suites); and
  `floor probe`'s temporary worker home is armed by the probe itself and the variable restored after.
  Under `last-before-end` only each qualifier's LAST block counts (a footer-shaped block in a test's own
  output is replaced, never added). The change's paths are read NUL-separated (`-z`, never quoted or
  trimmed; a path that is not UTF-8 fails closed). `derivedFrom` matches as `invalidatedBy` does, on the
  base's changes since the probe and on the change itself (a head that edits one cannot use the guide), and
  `cwd` refuses `.` segments, `:` and `""`. A check's `cwd` must be a plain directory of the tree it runs on,
  every component (a head that turns it into a link gets `could_not_run`). Base staleness reads a rename as
  the old path gone (`--no-renames`). The last block is kept per (block rule, qualifier). A type change
  (`T`: a tracked file replaced by a link, or a link by a file) counts with the deletions and renames: it
  is matched against `invalidatedBy` and `derivedFrom`, and it rules the creator's `affected` pre-pass
  (and derived targeting) out: the full check runs. `invalidatedBy` is also matched against the base's
  changes since the check was verified, as `derivedFrom` is. A STALE guide (a `derivedFrom` file changed on
  the base since the guide was last committed or since a check was verified, or in the change itself) may
  name outdated commands: in the directories it covers the floor runs the UNION of its checks and the
  detected ones (an identical argv in the same directory once; the detected ones say so in their
  `source`), more checks and never fewer. Accepted by design: a directory whose guide checks are all
  `verify`-only has no checks at the creator floor; the creator floor is fast feedback, and the verify
  floor runs every check before delivery. A guide check named `install` is the floor's install step (the
  install timeout, never compared with the base, a failure read as an environment finding); the floor's
  sandbox confines writes, not the network, so an install inside it reaches the registry as detection's does.
  A check `name` keys files the engine writes outside the sandbox, so a guide whose names are not 1-64 of
  `[A-Za-z0-9._-]` (or are `.` / `..`) does not parse (schema `pattern` too), and the base-cache record's
  file name is a sha256 of (head, dir, name) whatever they say. `floor probe` runs the guide's `install`
  check for the probed check's `cwd` first in every fresh copy (the retry's and `--check` included); an
  install that fails fails every probe ("install failed"). Staleness is fail-closed on its anchors: a
  guide commit the log cannot name, a verified block with no hex commit, or an anchor that is not an
  ancestor of the base (a pre-squash commit, one a shallow clone lacks) makes the guide stale. The
  creator's `affected` pre-pass reads git's D/T list directly (a path removed from the index but still on
  disk is both removed and untracked). In a stale union a covered directory's detected `install` runs
  first, before every guided check, and a detected check a guided one already runs (argv and dir; a
  derived targeted set included) runs once.
  A guide's `results.how.env` is set on the command INSIDE the floor sandbox only, through `env` after the
  launcher (`[wrapper…] env K=V… <exe> …`); the launcher (bwrap, sandbox-exec) keeps the floor's
  sanitized environment, so a non-setuid bwrap never sees a guide's `LD_PRELOAD` before it arms (with no
  launcher, the spawned process is the command and gets the env directly). At load, env names must be
  `[A-Z_][A-Z0-9_]*` and never a loader or shell hook (`LD_*`, `DYLD_*`, `BASH_ENV`, `ENV`, `SHELLOPTS`,
  `BASHOPTS`, `IFS`, `GCONV_PATH`, `LOCPATH`; schema `propertyNames` too). In a shallow history an anchor
  at the shallow boundary (where `git log` sees the guide "added"), or a boundary that cannot be read,
  makes the guide stale.
  **Exclusion ships DISABLED.** `WICKED_FLOOR_EXCLUDE` exactly `on` or `1` (read once per floor run, never
  trimmed or case-folded) enables it; unset or anything else, it is off: a failing head over a red base escalates as `base_red_unseparated` ("exclusion disabled
  (WICKED_FLOOR_EXCLUDE)") with both logs, and the base's list, the one-test runs and the deselected head
  run are never executed. A usable guide still names the checks, is still checked at load and for staleness,
  and `floor probe` still works. The cost, plainly: until exclusion is enabled, every repo whose base is red
  escalates to the operator (the floor override, core#1061/#1065) instead of passing on its own failures. A failed head check is
  compared with the base: a green base makes it a `new_failure`; a red base, for a guide check, is listed by
  the guide's `list` piece, its results (`text` line rules and blocks, or `junit`) nominate the
  failing ids the list holds, each is confirmed by its exit code run `alone` on the base (`failedExit`), and
  the head runs once more with them `deselect`ed — that exit code decides (`pass_excluded`, "1 pre-existing
  excluded: t::a"). Precise means each id is unique in the base list by (qualifier, id), at most once in the
  head's, under the same qualifier on both, and the head's own list with them deselected lists exactly the rest
  (the runner's selection is the precision check). Exit codes: one outside `failedExit` and 0 (a crash, a
  build error) is `could_not_run`, on the head's run and on its deselected run; a red base whose results name
  no test has no candidates (`base_red_unseparated`); a deselected run that fails naming nothing is a
  `new_failure`, so exclusion never passes a failing run. A guide check is relied on only when every probe passed
  (`wicked-core floor probe --repo <dir> --guide <file> [--check <name>]`: list, run, ids, alone,
  deselect, mutation, multi — two mutations, both parsed, both deselected — affected, and version, in a scratch
  copy under the floor sandbox; it writes `verified`; the probes need a green clean run (a red one fails them,
  "needs a green base"), a mutation names exactly its test, `alone` on the mutated test runs exactly it, and
  mutations are written inside the check's directory, never through `..` or a link; the probes run in three
  FRESH copies of HEAD (clean: `list`, `run`, `version`; the first mutation: `mutation`, `affected`; both:
  `multi`, `ids`, `alone`, `deselect`), each mutation written before any repository command (the install
  included) runs in that copy; when any probe fails the
  whole probe re-runs once on fresh copies and that retry's results are recorded, each `(retried)`:
  `pass (retried)` is relied on, any `fail: … (retried)` leaves the check unverified; a check with no `list`
  piece is not probed; a junit testcase a filter skipped counts as neither passed
  nor failed; it never runs in the operator's worker home: unless `WICKED_WORKER_HOME` is set explicitly,
  it creates a fresh worker home under the system temp dir and removes it at the end). Deselect tokens from
  the first per-id token onward repeat per id, so a flag and its value are one token (`--skip={id}`); `{id}`
  values fill whole argv elements verbatim and never pass through a shell, so no escaping is needed; appended
  tokens compose around an argv's `--` (those before their own `--` go before it, the rest after one `--`;
  a second `--` is never emitted), and `{ids:re|}` among the per-id tokens is refused; for a
  runner that takes a regex, `{id:re}` is the id regex-escaped (per id) and `{ids:re|}` every id escaped and
  joined by `|` in one token (`--testNamePattern=^(?!(?:{ids:re|})$)`). The probes must also have run on an
  ancestor of the base, with no `derivedFrom` file changed since, no touched file matching `invalidatedBy`
  and, when the check declares a `version` command, the runner still printing `verified.runnerVersion` (the
  probe records that command's first output line); otherwise
  the check runs exit-code only and a red base escalates as `base_red_unseparated` (the operator's floor
  override, core#1061/#1065, is the path through), with `decision.guide: {present, usable, reason}` saying
  why. With no guide, main's detection and derived targeting are the fallback; a guided base narrows only
  through its `affected` piece (at the creator), and the verify floor runs the full check. A deciding run that
  fails on an oversubscribed host is re-run once with the same argv after waiting up to 30 s for headroom
  (`WICKED_REPO_CHECKS_RETRY_WAIT_S`, at most 600): exit 0 is `passed on retry (flaky)`, a second failure
  under load is `flaky_twice` (denies). Deleted: head-side classification (`classify`, the binary qualifiers,
  `LineScan`, the `env_cannot_run` class and launcher signatures, the isolated and vitest re-runs, the
  load-class and env-crash re-runs, `MAX_FLAKE_RERUN`, the environment signals), the 4 KB ring buffer as a
  source of truth, and #1066's own runner modules (`floor_runner.rs`, `floor_affected.rs`). Every stream is
  stored once, content-addressed (sha256), in the run's log store, garbage-collected by age at every floor's
  start (finished blobs after `FLOOR_LOG_TTL` = 7 days, `.part-*` after a day, oldest-first over
  `WICKED_FLOOR_LOG_CAP_GB`, default 5, never anything modified in the last 24 hours; a dedup or a reused
  cache record restarts a blob's age, and eviction re-stats first), with a lazy line TOC and ranges read by
  ref and verified against the hash (`floor_log`). The seed guide for wicked-core itself is committed: its
  gate checks (fmt, typecheck, clippy, the workspace and `--features postgres` builds, and core-ts's fmt,
  clippy, test, `finalize-dts` — checked against a copy, so no tracked file is rewritten — and `tsc` after a
  guided `install` in that cwd, detection's own `npm ci --ignore-scripts --no-audit --no-fund`, as CI
  gates them) run on exit codes — the builds and the core-ts ones at the verify stage only (`stage: ["verify"]`), so the creator
  floor stays fast and the verify floor runs everything before delivery; **its `test` check is UNVERIFIED until it is re-probed on main after this merges** (its `verified` block
  is stale by design: the floor reads it as "missing probe `version`", unusable, never as a parse error)
  (its `version` piece and the tightened probes postdate its last probe), so until then a red base on it
  escalates instead of excluding. The ubuntu CI job installs pytest and vitest so the pytest and vitest probe
  fixtures run there. Kept: the PTY grant (core#1060's Seatbelt rules), the load-aware bound, the base cache (now
  `{floor_policy: 12, head_argv, guide, run, toc}`, keyed by the guide check it ran under), `.wicked/checks.json`,
  the operator override and QE. Fail-closed reads: a results file (`results.how.path`) counts only as a regular
  file inside the tree, written since the run started (a leftover is removed before the run; one second of
  file-system clock slack), within the log cap (read without following a link);
  a stream the store could not keep, or a blob that cannot be read whole, escalates instead of reading as
  empty; a process ended by a signal is `could_not_run`; the launcher-failure check reads the merged stream
  when stderr is merged; the identical retry reuses the deciding run's env; `invalidatedBy` sees deleted and
  renamed-away files, and a change whose files cannot be listed makes the guide unusable; with an unusable
  guide a non-zero exit is a plain failure; an id is excluded only when unique across every qualifier unless
  `alone` and `deselect` both name `{q}`; a guide with an unknown field or no `checks` does not parse
  (detection decides); `affected` gets a root check's files, and none, one named like a flag, or any deleted or
  renamed-away file runs the full check; the `results.how` env reaches only the runs whose results are read
  (never a list, a one-test run, the deselected run or the version), and the base's results are read before
  its list runs; the JUnit reader judges each `<testcase>` on its own (a skipped twin erases nothing, two
  that ran count twice); `{id}`/`{q}` fill in one pass; the `affected` probe needs a `failedExit`, and `multi`
  a second failure other than the first mutation's; a deselected run that crashed is not retried; a
  "pre-existing" claim is judged on the check that denied, and rejected when the base's failures were
  established and the head still fails. A repository command may not redirect a write of the engine's (codex
  on #1066: a command that replaced its tree's root with a link to an outside directory got the probe's next
  mutation written there): every write the engine makes into a tree a command ran in, or may still be running
  in — the probe's copies, the base export (its directories and blobs), the guarded verify checkout,
  clearing a results file, removing the files the checks generated — goes through a HELD directory (the root
  opened `O_DIRECTORY|O_NOFOLLOW` before any command runs there, then `openat`/`mkdirat`/`symlinkat`/`unlinkat`
  per component with `O_NOFOLLOW`; a file is opened non-blocking and must be a regular file): a linked
  component is refused, and a swapped root leaves the writes in the original, detached directory. The base
  export is a FRESH directory made through the held worktree (one already at the path is refused); a linked
  export path still refuses the floor, fail-closed. The engine's READS and REMOVALS in such a tree go through
  the same held directory (sweep review on #1066): the base export is removed entry by entry relative to its
  own directory fds (a link is unlinked, never followed — a `tmp` or export directory swapped for a link to an
  outside directory no longer gets that directory deleted); a results file is opened through the held tree and
  its type, size and freshness are checked on the opened descriptor (a renamed-away tree, a FIFO or an
  oversized file reads nothing); every command spawned in a held tree first checks that the tree's root and the
  check's directory still are the held directories (else `could_not_run`), and on unix the command STARTS in
  that held directory by fd (opened through no link from the held root, entered with `fchdir` before exec), so
  a swap of the path after the check cannot move it (codex on #1066); the guarded verify checkout is
  re-checked by reading every entry through its held fd against the blob bytes (a directory swapped for a link
  to an identical outside copy is a change; a symlink materialized as a plain file where there are no
  symlinks is compared by its content, codex on #1066); the per-package `baseline_diff` config and the coverage notes are
  read before the first check runs. A red base that exited outside the guide's `failedExit` is not inventoried
  (it did not run to a test verdict: `base_red_unseparated`), and a reused receipt is validated before its age
  restarts. The macOS profile (shared by the floor, workers and
  validators) denies writes to each write root's OWN path, after every allow, so a sandboxed command cannot
  remove, rename or relink its root (Linux bwrap's bind-mounted roots already refuse it); entries below a root
  are unaffected. The base-cache record moved out of the check scratch (a sandbox write root) into the run's
  log store (`base-<sha256>.json`, aged out with the logs), so no check can plant or redirect it; the dead
  removal of an older engine's `base.idx` is gone. The log store's GC, dedup and refresh share one advisory lock (`<store>/.lock`). The macOS
  floor's test seam arms the private `TMPDIR` as production does. Wire (additive): every
  `repoChecksEvaluated.checks[]` entry carries `decision: {outcome, baseSha, baseFailing, excluded, logRefs:
  [{attempt, stream, sha256, bytes, truncated}], flaky, reason, guide: {present, usable, reason}}`, with
  `outcome` one of `pass`, `pass_excluded`, `new_failure`, `base_red_unseparated`, `flaky_twice`, `timed_out`,
  `could_not_run`, typed in core-ts (`RepoChecksEvaluatedEventJson`, `RepoCheckRunJson`,
  `FloorCheckDecisionJson`, `FloorLogRefJson`, `FloorGuideStatusJson`). `classification` keeps its tokens for
  older readers and gains `base_red_unseparated`; it no longer produces `env_cannot_run` or
  `unclassified_red_base`; `envCannotRun` is always `[]` (deprecated). Accepted costs: a repo without a usable
  guide gets no exclusion (a red base escalates) until onboarding writes and probes one; every failed check on
  a loaded host pays one retry and up to 30 s of waiting.
- **The floor override is also offered when the judge could not rule either.** core#1061's operator judgment
  over a failed repo-checks floor was refused whenever anything else stood behind the floor, and that included
  the judge's `judge_unavailable` no-verdict hold. So when the judge seats were benched (run 2ebd9da2, attempt
  9: copilot and opencode `quota_exhausted`) the two gates deadlocked. The floor override was refused because
  the judge was absent, and the judge never ran because the floor failed. A person standing in for a missing
  judge is already allowed at a `judge_unavailable` gate of its own (operator ruling 2026-10-20). Now the same
  judgment covers that hold: offered and taken when the only denial behind the floor is exactly the
  no-verdict record (`judge_unavailable` with no claim, rule, tool, phase or trimmed findings,
  `pipeline::judge_absent_behind_floor`). A judge that ruled (`agent_validator`), any other denial, and an
  unknown record still refuse it. The gate receipt, the run (`RunAssurance.floorOverrides`) and the delivery
  receipt carry both layers: the floor override, and the judge layer's own `operatorJudges[]` entry
  (`judgeStandIn`: source, the floor result id, the label "judge: operator (no judge seat available)"). The
  receipt's judge is `operator:<who>`. QE acceptance stays required, and later gates still run. The floor
  gate's offer clause is byte-identical; a sentence after the options names the judge's part.

- **A failed repo-checks floor's gate takes the operator's own judgment (action `operator_judgment`).** When a
  unit's repository checks failed, its escalation gate offered only retry, send back, reassign or stop, and a
  floor that kept failing on load flakes in untouched files or misread pre-existing reds left the run looping
  (run 2ebd9da2 parked after 8 attempts). The operator now has a recorded way on: the operator judgment a
  `judge_unavailable` gate already takes (`judge_by_operator`, the same `operatorJudges` record and
  `operator_judge` instrument), behind its own token, `HumanDecision::OperatorJudgment { rationale }`, because a
  plain approve at a floor gate is a retry. The written rationale is required: a blank one is refused before
  the gate row resolves, and the gate stays open. The gate receipt records an operator judgment overriding the
  floor (`operatorJudges[].floorOverride`: the layer, the floor result id
  `<run>:unit-<ord>:attempt-<n>:<layer>`, the tree, the label "floor overridden by operator"; the rationale is
  its `note`). The run carries it on its contract (`RunAssurance.floorOverrides`) and the delivery receipt
  aggregates it. It answers the floor only. The gate fold now keeps every layer that denied behind the winning
  one (`WorkUnit::denials_behind`), and the override is refused while any of them stands, when the fold left no
  such record (fail-closed), on a team member's step, on a tool or deliver step, and at every other gate
  (substance, deliverables and pinned-validator floors included). It never stands in for the judge, and QE
  acceptance is untouched: a required decision stays required (a judge-unavailable approve's QE skip does not
  apply), so the delivery still needs its PASS. The floor gate's prompt names the arm, consequence first,
  exactly where the engine would take it. Wire: `confirmGate(..., action: "operator_judgment")` with the
  rationale in `amend`.

- **A container seat's gate hook no longer refuses a call silently, and a killed gate hook is judged again.** In
  core#997's end-to-end run a claude seat's `cargo test` loop was refused with "the gate hook failed (exit 1): ;"
  and nothing else: no reason, no line in the daemon's log, no deny in the unit's decisions log. The host gate
  hook had not judged the call (the decisions log has no hook-fired line for it, and the same payload is allowed
  when run again), and the hook relay reported its death by a signal as `exit 1` with an empty reason. The relay
  now tells the outcomes apart. The gate hook's own allow (0) and deny (2) are answered as before. A gate hook
  ended by a signal before it answered is run once more, but only when it demonstrably left no verdict: the
  unit's decisions log did not change while it ran (a deny it recorded before it was killed is never turned into
  an allow by a second run). One 60 s deadline per call covers every run's payload write, wait and output
  collection, so a hook that never reads its payload, or a descendant that holds its pipes, cannot stretch it; an
  answer that lands after the deadline is a timeout, and the gate hook runs in its own process group, killed at
  the deadline (its exit is observed without reaping it, so the group id cannot be reused before the kill).
  Relay I/O threads still running count against the relay's connection limit. A hook token is resolved when it
  is used, so a call whose unit ended while its request was still arriving is refused, never judged, and a unit
  that ends while its call is judged gets neither a second run nor an allow: revoking a unit's token waits for its
  calls being judged, and a run starts, and an allow is committed, only while the unit is live and before the
  deadline, both decided under the unit's lifecycle lock. A refusal the relay cannot record in the unit's decisions
  log (an unwritable log) fails the unit at its end instead of leaving it able to pass. A unit's calls are judged one
  at a time (so what its log gains during a run is that run's), a deny the gate hook could not record itself is
  recorded by the relay, the relay's I/O threads are capped apart from its connections, and a call past the
  connection limit marks its unit to fail closed (read by a bounded worker within one absolute deadline, never on
  the accepting thread; past that pool, or when an overflowed line never completes, every live unit fails closed).
  The relay hands each call an id (stamped into every claim annotation, through one builder); a hook that sees it
  exits 3 when any record write failed or it recorded no decision, and the relay records that refusal itself. The
  gate protocol is now 3, so a hook binary without that exit is refused before a seat launches.
  Every other outcome is refused fail closed by the relay itself: a kill that may have left a decision, a second
  kill, another exit code, a gate hook that could not start or did not answer by the deadline, an unknown token,
  a payload that is not a tool call, or a hook request whose headers are oversized, too many or unreadable (now
  attributed to the unit its token names). The answer names the reason (the signal included), the daemon's log gets a line, and the unit's decisions
  log records it as an infra deny, which the fold replays as a `governanceHookFired` deny and which denies the
  unit. Unit tests run the run's own payload against gate hooks that die once, die every time, record a deny and
  then die, exit 1, deny, never read a payload larger than the pipe, or exit while a child holds their output,
  and send a live unit's token with 101 headers; a live test (`WICKED_CONTAINER_LIVE=1`) drives a real claude container seat through the gateway with a
  long `cargo test`-like loop, a call whose gate hook is killed once, and one whose gate hook keeps dying.

- **A container seat's cargo builds within the seat's memory limit.** A seat runs with a fixed memory limit
  (`WICKED_SEAT_MEMORY`, default 3g) and cargo's workstation defaults: one job per CPU, full debuginfo and
  incremental state. In core#997's end-to-end run a claude seat's `cargo test --lib seat_login::tests` of this
  repository had rustc SIGKILLed for memory (2 CPU / 5.9 GB runtime), and the same build with two jobs, no
  debuginfo and no incremental state compiled in 4m59s. Container seats now get those settings from a table
  beside the toolchain cache table (`SEAT_TOOLCHAIN_BUILD_ENV` in `worker_sandbox`, the same mechanism: a
  toolchain's settings are rows there): `CARGO_BUILD_JOBS` = the seat's CPUs, at most 2 (the runtime engine's CPU
  count, `info --format {{.NCPU}}`, which under a VM runtime is the VM's; the host's parallelism when the
  runtime does not answer it), `CARGO_PROFILE_DEV_DEBUG=0`,
  `CARGO_PROFILE_TEST_DEBUG=0` and `CARGO_INCREMENTAL=0`, each passed by name to the runtime and to landrun.
  A variable the operator sets (non-empty) in the daemon's environment is passed with the operator's value
  instead. A unit test pins the plan, the by-name pass-through and the override; a live test
  (`WICKED_CONTAINER_LIVE=1`, Rust seat base) compiles this repository's lib tests in a seat at the default 3g
  limit with the settings, and has cargo's default profile killed there (`WICKED_LIVE_SEAT_MEMORY` measures
  another limit: at 4g both profiles build, peak 3188 MiB and 3515 MiB).

- **A `judge_unavailable` gate can re-run its judge (`rejudge`).** When no judge seat could rule on a unit (every
  eligible seat failed as a seat, for example its container image would not build), the gate offered approve, which
  records the operator's own judgment ("judged by operator"), request changes, or reject. Nothing re-ran the judge
  once a seat could judge again. The new gate action `rejudge` (`HumanDecision::Rejudge`, napi
  `confirmGate(run, true, undefined, "rejudge")`) re-arms the judge on the same work: the unit is re-dispatched at
  the next attempt without running its seat, the judge reads the output the reviewed attempt captured, drawn by the
  engine's own selection from the run's roster as it stands (never the work's authors, the pinned validator's
  author, a team monitor of the reviewed attempt or a benched seat; a fallback judge as before). The default floor
  is not re-run: its last result on the unchanged tree stands (core#544); a declared verify floor re-runs its
  checks, as on every attempt. The attempt goes through the ordinary fold, so a REJECT, a
  failed floor or another seatless judge denies again. It is recorded as the new event `judgeRerunRequested`
  `{session, ord, attempt, fromAttempt, seats, previousReason, by}` before `resumed`, and it is never an operator
  judgment. It is refused, with the gate left open, at any other gate (a judge that ruled is never re-asked), at a
  team pause, and when no judge seat is eligible now; the refusal names each missing seat and why. The new read
  `Core::rejudge_readiness` (napi `rejudgeReadiness(runId)`, JSON
  `{applies, available, ord, eligible, missing: [{seat, reason}], reason}`) answers beforehand. The
  `judge_unavailable` gate prompt names the new arm. A re-judge whose judge fails again leaves its basis on the
  unit (the seat attempt still judged and its team monitors), so a second re-judge judges the same work with the
  same exclusions; the basis is cleared once a seat runs again. Any other answer at the gate voids a re-judge whose
  attempt never folded.

- **The repo-checks floor no longer writes its build output into the run's worktree.** The floor's host-side checks
  (fmt, clippy, test) kept their isolated `HOME`, package caches and `CARGO_TARGET_DIR` in
  `<worktree>/tmp/wicked-checks/`. A run keeps its worktree after it ends (a parked run keeps it for a retry), and
  nothing cleaned that ignored directory: on a cargo repository it reached about 16 GB per run, and two runs took
  the daemon's disk to 99%. The scratch now lives in the engine's cache area,
  `<worker home>/repo-checks/<repo key>/<run key>/`, grouped per repository (the directory its run worktrees sit
  in) with one leaf per run, keyed by the worktree and the exact run id (two runs whose ids sanitize to one
  worktree path still get two leaves), and the OS write boundary arms that leaf as a write root. A leaf a floor
  still holds when its run's worktree is removed is marked orphaned, never reused (the mark is checked again
  under the floor's lease), and deleted when that floor ends or by the next cap pass. The startup reaper removes
  every run's leaf over a worktree it reaps, since a sanitized directory name cannot spell the raw run id back. Nothing named
  `tmp/wicked-checks` is created in a worktree any more. The one thing the floor still writes in the worktree is
  the run base's transient source export for the baseline diff, now `tmp/wicked-floor-base/`, removed as soon as
  its result is cached and at the start of every floor. It stays there so a base check that calls git (a
  `build.rs` running `git rev-parse`) still finds the enclosing repository; the base's build output goes to the
  leaf. The leaf is per run, not shared by a repository's runs:
  cargo decides freshness by mtime, and two worktrees of one repository build into the same artifact names, so a
  run whose files are older than another run's last build is handed that run's binaries, a false pass (the same
  seam core#480 closed for head and base). A shared directory would also let one run's build scripts plant
  artifacts that another run's floor executes. Every floor of a run reuses the run's leaf, so the run's builds are
  as warm as before. The disk is bounded in three ways. Before each floor, a repository whose leaves total more
  than `WICKED_REPO_CHECKS_CACHE_CAP_GB` (default 20) loses other runs' least recently used leaves until it fits.
  The floor's own leaf is cleaned only when it alone is over the cap, and each removal is logged. A leaf a floor is
  using is never removed: each floor takes a shared lock on `<run key>.lock` before the cap pass, and the cap
  deletes a leaf only under an exclusive lock, one pass per repository at a time. A run's leaf is
  deleted wherever the engine removes, reaps or cleans the run's worktree, including a dirty tree it keeps. The
  0-byte lock files are kept, so a floor already waiting on one never holds a lease the cap cannot see. A
  guarded verify or deliver checkout's leaf is deleted with the checkout. The checks, their order, their
  environment variables and their verdicts are unchanged; only the directories the variables name moved. A
  worktree whose `tmp` is a symlink or a file still refuses the floor (`passed: false`, the same reason), and a
  base export the floor cannot clear, or cannot even inspect, refuses it too. Leftover
  `tmp/wicked-checks/` directories in existing worktrees are not migrated (only a base export an older engine
  left in one is removed, as that engine did at every floor); the existing ignored-file clean of a retained
  worktree still drops them.

- **agy signs in with a Gemini API key, and its container seat runs on it through the gateway, still benched.**
  `wicked-core seat-login argv agy` opens agy's login container. It has no network and runs a prompt that does not
  echo: the operator pastes a Gemini API key from Google AI Studio, and agy itself never runs. Ingest checks the
  paste and stores it as the broker's `agy.gemini.key`; a refusal names its reason and repeats nothing of the
  paste. Status reads it as an API-key sign-in with no expiry. Sign-out empties it, and nothing renews it.
  - The gateway's new Gemini route listens on port 4013 and admits only agy's unit keys, read from
    `x-goog-api-key`. It sends the broker's key in that same header to `generativelanguage.googleapis.com` over
    TLS and passes the native wire through (agentgateway v1.6.0 `backendAuth.key.location`).
  - The seat holds only its unit key: `GEMINI_API_KEY` is the unit's key and `GOOGLE_GEMINI_BASE_URL` points at
    the route. No Anthropic or OpenAI variable reaches it.
  - The floor writes `~/.gemini/antigravity-cli/settings.json` (`{"modelProvider":"gemini"}`) into the seat's
    own home, never through a link a seat planted there, and mounts it read-only. The seat cannot point agy at
    another provider.
  - Egress: the API-key path needs only the route. agy's other hosts (`antigravity-unleash.goog` feature flags,
    `play.googleapis.com` telemetry) are refused at the gateway's CONNECT listener unless
    `WICKED_SEAT_EGRESS_HOSTS` names them, and the turn does not wait on them.
  - An existing gateway state gains the route on its next provisioning, like any new default route.
  agy stays `enabled_for_council = false` and `seat_eligible_for_work = false`. A new live test
  (`WICKED_CONTAINER_LIVE=1`, FAKE keys only) runs the journey through the real gateway, the agy 1.4.2 seat and
  the floor against a fake Gemini API: signed out and refused, the key pasted unechoed, ingest, a governed turn
  whose upstream sees the broker's key and never the unit's, another agent's unit refused on the route, and sign
  out.
- **agy (Google's Antigravity CLI) has a container seat: its image, its carrier and its stream-json, still
  benched.** The seat image installs a CLI from npm or, for a CLI not published there, from its vendor's release
  tarball: agy 1.4.2 (build 4835981233356800) from Google's archives, pinned per architecture with the sha256 the
  Homebrew cask publishes for the release (their sha512 match Google's update manifest; Google signs nothing). The
  build checks the sha256 before it unpacks anything, fetches over https only, and installs the one binary
  root-owned and read-only at `/usr/local/bin/agy`, so agy skips its self-update. The pin (version, build and both
  checksums) is in the image tag. Every seat image's tag changes with this release, because the seat Dockerfile
  changed: each rebuilds once on first use. On the container floor an agy unit runs as
  `agy --dangerously-skip-permissions --print-timeout <budget> --output-format stream-json -p=<prompt>`:
  - The prompt is glued to its flag, after every engine flag. agy refuses `-p -- <prompt>` and any `-p` value
    that starts with `--`, glued or not (exit 2), so a prompt that starts with `-` rides with one leading space.
  - `--print-timeout` is nine tenths of the unit's deadline, so agy ends a long turn itself. A turn it cuts off
    still exits 0 with a `SUCCESS` result; the carrier reads agy's stderr notice and settles the turn as not done.
  - The permission flag mirrors codex's sandbox-off under the floor. Headless agy soft-denies every shell
    command and exits 0. Inside the container the floor is the boundary: a fenced unit's tree is mounted
    read-only, Landlock holds, and the only egress is the gateway. Never on the host floor.
  - stdin is a pipe closed at once. On `/dev/null`, agy waits out its 60 s sign-in prompt whatever
    `--print-timeout` says.
  - agy's home is its configuration home, so the seat runs with the carrier's engine-owned seat home (a
    writable mount) in place of the tmpfs `HOME`. Its conversations survive into the next unit's container, which
    resumes them with `--conversation <id>`, read off the stream's `init`.
  - Its Landlock policy alone also admits `/dev/ptmx` and `/dev/pts`: agy's shell tool runs each command on a
    pseudo-terminal, and without them no command runs.
  - The adapter reads the unit's text from the `result`'s `response`. Its usage is summed over the process's own
    steps (fresh plus cache-read in; output with thinking), never the `result`'s total, which is cumulative over a
    resumed conversation. Tools come from the tool steps, and files from their `TargetFile` and `AbsolutePath`. A
    non-`SUCCESS` result puts its `error` in the text.
  - Exit codes 1, 2 and 3 are named on the unit's record: no response, a usage error, an error after a partial
    response.
  agy stays `enabled_for_council = false` and `seat_eligible_for_work = false`, and an online agy seat is still
  refused at arming: it has no gateway credential route until its API-key and sign-in paths land. One live test
  (`WICKED_CONTAINER_LIVE=1`) builds the image and runs agy seats through the real floor against a fake Gemini API
  (no account, a fake key). It covers the PTY grant, the stream, a resumed conversation from the seat home, a `--`
  prompt and a cut-off turn.
- **A container seat's cargo cache is pinned outside its tmpfs HOME, and proven live with this repository's
  lockfile.** A seat's `HOME` (`/home/seat`) is a 512 MB tmpfs, and `cargo fetch` of wicked-core's lockfile writes
  about 684 MB, so a cargo home there fails with `No space left on device (os error 28)`. The engine already
  points `CARGO_HOME` at the seat's persistent cache dir on the host (`<worker home>/cache/<cli>/cargo`), binds
  that dir read-write at its own path, and passes the variable by name to the runtime and to landrun. Nothing
  tested that, and a hand-built seat container that omitted the variable was read as the engine's behaviour. Now
  a unit test pins the plan's `CARGO_HOME`, the read-write bind, landrun's grant over it and both
  `--env CARGO_HOME` pass-throughs. A live test (`WICKED_CONTAINER_LIVE=1`, with `WICKED_SEAT_BASE_IMAGE` naming a
  base with a Rust toolchain) runs `cargo fetch --locked` of this repository in a seat rendered by the engine's
  own path, through the gateway's egress allowlist: about 683 MB land in the host cache, `HOME` stays empty, and a
  second seat fetches the same lockfile offline from that cache. Without the variable the same seat fails with
  `No space left on device`. The cache table is now keyed by toolchain (`SEAT_TOOLCHAIN_CACHES`: cargo, npm,
  yarn, pnpm, pip, uv, go, xdg, with the same variables and dirs as before), so another toolchain is one row.
  The policy is unchanged. There is one cache dir per CLI, shared by its seats across runs and repos (cargo's
  lock serialises concurrent fetches). No run deletes it; cargo's own cache cleanup drops entries unused for
  months, and the operator may delete the dir at any time. Build output is not cached there: it goes to
  `<worktree>/target` under the full posture, or to the unit's own scratch under a fenced posture, whose tree is
  read-only.
- **A container seat reaches the hosts `WICKED_SEAT_EGRESS_HOSTS` names, whatever an earlier daemon persisted.**
  The gateway's CONNECT allowlist was read from the daemon's environment only when its state directory had no
  `config/gateway.json` yet; after that, every daemon served the list the first one persisted. A state directory
  first provisioned with the variable unset kept `[]`, so a daemon started later with
  `WICKED_SEAT_EGRESS_HOSTS=index.crates.io,static.crates.io` served no egress route: the gateway logged
  `route not found` for `tls.sni` `index.crates.io` and every seat's cargo failed with
  `[35] SSL connect error ... unexpected eof while reading` (claude and codex seats alike). Now each provisioning
  of the gateway (a fresh start or the takeover of a running one) replaces the allowlist with this daemon's
  `WICKED_SEAT_EGRESS_HOSTS`; `gateway.json` only records it. The semantics are unchanged: only the named hosts, by
  TLS SNI, and none when the variable is unset or empty. A host the daemon stops naming loses its route, including
  one only an edited `gateway.json` named. For cargo and crates.io, `index.crates.io,static.crates.io` is the whole
  list: the sparse index names `static.crates.io` for downloads, and the API host `crates.io` is not needed to
  fetch. A git dependency or another registry needs its own hosts. One new live test
  (`WICKED_CONTAINER_LIVE=1`) runs `cargo fetch` from a seat's namespace; its cargo leg needs
  `WICKED_SEAT_BASE_IMAGE` naming a base with a Rust toolchain.

- **An operator retry re-runs a unit's failed floor once, even on an unchanged tree.** core#544 made a rework that
  leaves the tree unchanged carry the unit's last floor result forward ("this unit's last floor result on this tree
  stands"), so a no-change rework could not admit a tree the floor had failed. That also made one flaky check
  permanent: the automatic floor round changed nothing and carried the failure, and the operator's "Retry this step
  with a note" did the same, so the only answers left were Stop or a code change. Now a plain approve at the
  escalated unit's gate (retry, with or without a note) arms ONE re-run of that unit's floor
  (`RepoChecksReport.recheck`) when its last floor failed on a known tree. The next attempt runs the repository's
  checks on the tree as it stands even when it changed nothing. The fresh report replaces the stored one and alone
  decides the gate: it passes only when the checks pass, and a second failure escalates as before. A new
  `floorRecheck` event (`reason: "operator retry"`, `tree`, `previousOutcome`, `outcome`, `passed`) follows the fresh
  `repoChecksEvaluated`, so the gate history shows both results. The fold consumes the request, so the re-run happens
  once per operator retry. The automatic floor round, `request_changes`, and every other re-entry keep the
  carry-forward, so a deterministic failure is never re-run in a loop. Tests: `tests/floor_gate_actions.rs`
  (approve-retry on an unchanged tree re-runs once and escalates again on a deterministic failure; a flaky failure
  clears and the unit proceeds to verify; the automatic round still reuses the result), `event.rs`
  (`floorRecheck` wire shape).

- **A review no longer fails on what only delivery can show; the deliver gate lists it instead.** Two governed
  reviews (the core#840 and core#997 runs) failed acceptance items such as "CI green on ubuntu/macos/windows" and
  "PR body says `Closes #N`": the CI run and the pull request do not exist until the deliver phase pushes, so the
  review could never pass on its own. The reviewer's brief (`review_context`) now has a fourth item status,
  `ITEM <n>: DEFERRED — <the delivery artifact it waits for>`, with one rule: judge only what the run's tree and
  the floor record show before delivery. A criterion that needs CI on the opened pull request, the PR's title or
  body, a merge or a release is DEFERRED, never PASS and never FAIL. An item that mixes the two FAILs when its
  in-run part fails, because a deferral never lifts a failing in-run part. A DEFERRED item never fails the unit. An
  intent may also list such checks under an `After delivery:` label: the checklist ends there, and the brief
  numbers those checks after the in-run items for the reviewer to answer DEFERRED. The engine does not check CI or
  the PR body after the push. So the deliver gate's card now ends with every item a counted review of the run
  deferred (an approved verdict, or a verdict the operator landed). Each item is named with its review unit, as a
  check for the operator to make on the opened pull request before merging. Unchanged: the `VERDICT:` line is
  still the only thing the gate parses, and a deliver card with nothing deferred reads as before. Item lines that
  end in a code span now keep their closing backtick.

- **A claude seat in a container can read and edit its own worktree under `~/.wicked/repos`.** Crew registers
  repositories under `~/.wicked/repos`, and `.wicked` is one of the directories the worker fence always denies
  (`Read`/`Edit` over `~/.wicked/**`, for estate's stores). A seat container mounts each host path at the same
  path, and Claude's deny beats any allow, so a governed claude creator was denied Read and Bash "in a directory
  denied by the permission settings" in its own run worktree. Inside the container that rule protected nothing
  else: estate's stores are not mounted there. Now, once the container floor has armed a claude unit, both fence
  carriers (the `--disallowedTools` argv and the governed settings file) are narrowed to the container's mount
  plan. A fenced directory with one of the unit's working roots strictly under it (the tree, its git state, the
  repository boundary, its handed write and read roots) loses its blanket rule. Every other mounted entry under it
  is denied by name instead, and what is not mounted does not exist in the seat. A fenced directory that is itself
  a seat-writable root refuses the launch as a configuration error. Unchanged: every other fenced directory
  (`.ssh`, `.aws`, `.claude`, `.wicked-crew`, ...), the state-home rules, the credential-file rules, the Bash verbs
  and the whole host floor. A mount that exposes more of a fenced directory than the plan names (a bind at or above
  it, or one above the working roots) keeps the blanket. A seat's read roots (the gate hook's `WICKED_READ_ROOTS`) are
  now mounted when the floor arms, and nowhere later, so no mount lands past the narrowed fence.

- **A claude container sign-in no longer asks the operator to paste the token back.** The operator pastes only
  the browser's authorization code, into claude's own "Paste code here if prompted >" prompt. Copying the long
  token out of studio's browser terminal and pasting it back unechoed was the step that kept failing. The login
  script now runs `claude setup-token` under util-linux `script`, so claude still has a real terminal, and captures
  its output to an owner-only file in a fresh `mktemp -d` directory on the login container's tmpfs `/tmp` (never
  the login volume). A python3 reader replays the capture onto a screen of the terminal's size (`stty size` when
  claude exits). It parses escape sequences the way ingest's stripper does; only cursor moves, erases, autowrap
  and the alternate screen act, so Ink frames that were erased and redrawn count once. It finds the first
  non-blank row after "Your OAuth token" holding `sk-ant-oat`. It joins a continuation row only when the row
  before it ended at the terminal width and the next row holds token characters alone at the same column, so
  "Store this token…" is never joined. Only the token is written to `wicked-setup-token`. The capture is deleted
  as soon as it is read, and by a trap on exit, HUP, INT and TERM. Ingest still checks the token with
  `setup_token()`. When the token cannot be read (no row, text around it, a continuation at another column or
  width, two different tokens, or no util-linux `script` or python3), the script says "could not read the token
  from claude's output" and asks for the paste exactly as before. Both paths then print "wicked: token received
  — checking it with Claude now, this can take up to a minute; there is nothing more to type". Echo stays off, so
  Enter pressed while ingest runs shows nothing. Ingest's missing-token error now says the token was "neither read
  from claude's output nor pasted back". `script` (util-linux 2.41.5, bsdutils is Essential) and python3 3.13 are
  in the built `node:22-trixie-slim` seat image.

- **A claude sign-in in studio's terminal: mouse reporting left on by claude made copy select nothing and clicks
  pollute the paste.** `claude setup-token` turns xterm mouse reporting and its keyboard modes on (the kitty
  keyboard protocol, modifyOtherKeys, synchronized output) and exits without turning them off. In studio's terminal
  a drag then went to the program as clicks, so it selected nothing and Cmd+C copied nothing. Each click also sent
  an SGR mouse report (`ESC [ < b ; x ; y M`) into the login script's input, where its letters and digits counted
  as token text, so the script kept asking for "Enter once more". The terminal's answers to claude's queries (DA1,
  DECRQM, OSC 11) also arrive after claude exits and land in front of the paste, even when nothing is clicked.
  Either way the saved paste carried escape bytes and ingest refused it as "not a `claude setup-token` token". The
  script now turns those modes off after `claude setup-token` exits (not the alternate screen, which would clear
  the token from view). Its read loop drops escape sequences from a line before testing it, so a line of only
  clicks or answers counts as empty. Ingest strips terminal control sequences (CSI, including mouse reports and
  kitty or modifyOtherKeys key encodings, plus OSC, DCS, SS3 and the bracketed-paste markers) with one stripper,
  then checks the shape. A refusal now names the check that failed: text before or after the token, a space
  inside it, no `sk-ant-oat` token, longer than a token, the token more than once, or shorter than a token. It
  never repeats any part of the paste.

- **A claude container sign-in keeps the whole `claude setup-token` token.** claude's TUI wraps the ~108-character
  token across two rows, so a copy of it carries a line break. The login script read one line with bracketed
  paste off: a copy of both rows landed only the first row (a truncated token that passed the shape check), and a
  copy that began on the blank row above landed nothing. The script then exited "no token was pasted" and the
  window closed before the operator could read it. Ingest reported `signed out; missing claudeAiOauth.accessToken
  …`. The script now puts the terminal back in line mode (`stty sane`) and turns bracketed paste on. It reads
  until the paste's closing bracket and skips blank lines, and it says so when the token is saved. A terminal that
  does not bracket pastes ends the token with one Enter more (the script asks for it), so a wrapped row is never
  taken for the whole token, and a paste whose closing bracket never came (the window closed mid-paste) saves
  nothing and is refused at ingest. Ingest joins the pasted rows. When nothing was pasted back, the error now says
  that, not the OAuth-record wording, even when claude left a settings file without a credential in it.

- **A member view left behind by an engine crash is swept at startup (follow-up to core#1034).** A member turn's
  read-only view under `<temp>/wicked-core-member-view/` is removed when the turn ends, but one a crash mid-turn left
  behind stayed forever. Engine startup now removes, once per process, the views there that are older than 24 hours
  and that no live turn holds: on unix a turn holds its view directory under a shared `flock` from preparation until
  the view is dropped, and the sweep removes a view only when it can take that lock exclusively, so a live turn's view
  is never removed, whichever engine owns it (the `:7701` and `:7721` daemons share the host's temp dir) and however
  long its budget. Windows has no such lock, so the age alone decides there. Removal is `std::fs::remove_dir_all`,
  which unlinks a symlink and never follows one, and nothing is swept unless the view root is a real directory owned
  by the engine's user.

- **Team members read the repository, read-only (DES-TEAMING-002 §8.8).** Since core#1021 a member turn ran in its
  seat's container with no repository mounted, so it saw only its prompt (the diff, the criterion, the evidence):
  help answers and appeals had nothing to read. Each member turn now gets the tree it is about — a checkpoint
  batch's snapshot (the tree its diff ends at), the settled tree at the final pass, the tree as it stands for a hold
  round, an appeal or a help question — never the live worktree, which the worker may still be writing.
  - The tree is written from the object database into a private per-turn directory
    (`<temp>/wicked-core-member-view/<member run id>`, `0700`, files `0444`; no `.git`, no smudge filter or hook), and
    removed when the turn ends. A tree over 512 MiB, or one that cannot be written, gets no view, and the prompt says
    so.
  - It is mounted into the member's seat container read-only at the same path (`container_floor::add_read_view`): a
    `readonly` bind plus a Landlock read grant. A writable bind or a mask overlapping it refuses the turn; off the
    container floor a member turn carrying a view is refused. Nothing else of the host is added, and egress stays
    gateway-only.
  - The prompt names the path and says it is read-only. claude reads it through `--add-dir`, and the reviewed tree's
    own `CLAUDE.md` is not loaded into its reviewer. copilot reads it through `--add-dir`; codex's sandbox is already
    off inside the container, and pi has no path rule. Whether opencode's own permission rules let a headless
    `opencode run` read a path outside its working directory is unmeasured; the mount is read-only either way.
  - `member.joined` gains `repo_view: "read_only"` (absent when the member reads only its prompt). The field is
    additive, and older rows re-serialise byte-identical.
  - DES-TEAMING-002 §8.8 now records the two core#1022 teaming rules as operator-approved (2026-10-18).

- **A claude seat in a container runs what the gate allows (core#1027).** The relayed gate hook answered an allowed
  call with `{}`, which hands the call back to claude's own permission flow; under the engine's
  `--permission-mode acceptEdits` in a `-p` session that flow refused `node`, `env`, compound Bash and reads outside
  the worktree ("This command requires approval"), so claude could not be a QE unit, QE reviewer or capture seat.
  The relay now answers claude's documented `hookSpecificOutput.permissionDecision: "allow"` (a JSON object the gate
  hook printed rides along; a decision it states is kept). Deny still denies, and claude's own deny rules still
  block an allowed call. The live container test now runs the engine's real posture instead of
  `--dangerously-skip-permissions`, which had hidden this.

- **A step's creator is never offered as its own monitor (core#1028).** The team supervisor walked the plan's
  candidates (a pool monitor first) and recorded `member.joined{status:"failed", error:"… the creator's own seat
  instance …"}` for the unit's creator before seating a distinct one, which studio showed as "<seat> could not
  watch". The creator (a member on a team step, a failover's seat) is now dropped from the candidates before
  admission: no failed join names it, and when it was the only candidate the record says no distinct seat is left.
  A failed join now means an eligible seat that could not open.

- **The built-in presets hand their independent read steps to the team (DES-TEAMING-002 §8.8, operator decision
  2026-10-18).** No preset marked a step `owner:"team"`, so the PA did every step that was not a review or a test.
  Now `bug` triage, `capture-learnings` churn and hotspots, `learn` research and `mcp-server`
  source-discovery run on a member seat, and the PA accepts or rejects the result at its next boundary; one PA still
  builds. Two distribution rules make that safe on a small roster:
  - a member step with no signed-in seat distinct from the PA no longer refuses the run: it runs on the PA, disclosed
    on `unitDistributed.seatConstraint` (and run as the PA's own step, `member_step.replanned`);
  - a member's read step (recon stage, neutral role, no code) authors nothing: one rule
    (`pipeline::authors_by_dispatch` / `authors_work`) keeps it out of the evaluator fence, the dispatch author stamp,
    `work_authors` (the gate's `same_seat_evaluator` and the re-seat) and the fallback judge's set (a floor fix on it
    still records its fixer as an author), so on a two-seat roster the review of
    the PA's build still has its distinct seat. A member build still is an author.

- **Team members (monitors) run again, in their seats' containers.** Since the container seat floor (#927, opt-in
  2026-10-13) and C5 (#950, default 2026-10-15), every member a team run's score asked for was refused before it
  opened (`member.joined{status:"failed"}`, "team monitors ran over ACP, which is removed from the seats"): no run
  had a member watching its steps. A member turn is now one of the engine's own one-shot sessions (session
  `team-member`), run through the run's step runner like a judge or a council ballot, so it takes the seat floor's
  arming: the member seat's container, its brokered sign-in, the gateway as the only egress. It is read-only by
  construction (no repository mounted, no gate hook, no MCP channel): the diff it reviews is in its prompt. Because
  a turn keeps nothing, every batch restates the member header and names the files the step changed in earlier
  batches, and the hold round and a step appeal restate the criterion and evidence (`MonitorHost::one_shot`). A
  member's turns are cancelled when it is closed or its run ends (`MonitorHost::close_run`). The labelled host
  floor (`WICKED_SEAT_FLOOR=host`) hosts no members and says so on `member.joined`.

- **A credential the platform put into a seat never leaves with the work (core#1024 follow-up).** Since core#1024
  the claude seat holds the operator's `claude setup-token` token in its environment, so a unit's own code could
  write it into the worktree. The new seat-secret guard (`src/seat_secret_guard.rs`) searches everything the work
  adds (file contents, file and directory names, and commit messages, including a commit a later one "removed" it
  from) for every credential the seat launcher injected (registered at injection in `container_floor::arm`), and
  at delivery also for the token the broker holds now. It runs in two places:
  - **each unit's settled diff** (objects new since the unit's dispatch baseline): a match fails the unit with
    `SEAT-CREDENTIAL — unit N left a credential the platform put into its seat in the work: <where> holds <kind>`;
  - **the delivery** (`deliver_lift::lift_and_reverify`, before the deliver command runs; objects new since the
    run's base and not already on any remote-tracking ref): a match refuses it with `deliver: SEAT-CREDENTIAL — …
    Nothing was pushed`. A scan that cannot complete refuses or fails too.
  The search is an exact in-process substring match over the raw value and its base64 forms (every alignment,
  both alphabets). Refusals name the file (or which commit's message) and the credential's kind; the value never
  reaches an argv, an error, a log line, an event or a test (tests build their fake token at runtime). Nothing is
  scanned when no seat was handed a credential.

- **The seat credential broker no longer impersonates any vendor's client (core#1024).** core#1012 made the
  broker's own OAuth refresher send the pinned CLIs' User-Agents (and pi's Copilot exchange sent VS Code Copilot
  Chat's identity headers) to get past the providers' refusal of `curl`. That is gone; the broker makes no token
  request at all:
  - **codex, pi, opencode** sign-ins are renewed by the agent's own CLI on this host, the way it renews itself, in
    a throwaway `env -i` home under the gateway directory (the core#986 host-login isolation): codex by
    `codex app-server`'s `account/read` with `refreshToken: true`; pi by `pi auth print-bearer-token --provider <id>
    --min-expiry 16m`, one entry at a time (its Copilot exchange is pi's own); opencode by `auth import`, `models`
    (provider load renews its ChatGPT sign-in within five minutes of expiry) and `auth export`, on a private
    `--standalone` server. The broker writes the CLI's own record into the CLI's own store, reads it back, and
    deletes the home; the record never reaches argv, the environment or a log, and a CLI's output is discarded.
    A changed store is always taken (a rotated refresh token is never dropped). A CLI that is not installed, or
    cannot renew, is a failed refresh with a plain reason; the seat runs until the credential expires, then it is
    signed out until the operator signs in again.
  - **claude** seats sign in with `claude setup-token` (the login container runs it; the operator pastes the
    long-lived token it prints back once, unechoed). The seat's claude sends that token itself
    (`CLAUDE_CODE_OAUTH_TOKEN`, handed to the runtime client's environment, never argv) and its unit rides
    `x-wicked-unit` (`ANTHROPIC_CUSTOM_HEADERS`); claude's gateway route passes the client's Authorization through
    unchanged, strips the unit header and any `x-api-key`, and injects nothing. Nothing renews it. A record from an
    earlier `claude auth login` keeps working until it expires; when it falls due the refresh fails with "sign
    claude in again". pi's Anthropic route is unchanged.
  - copilot's account reads (`copilot_internal/user`, `/models`) carry curl's own User-Agent, and the test suite
    now fails if a vendor client identity (`claude-cli/…`, `codex_cli_rs`, `GitHubCopilotChat`, `editor-version`,
    a `vscode-chat` integration id, `curl -A`) is spelled in the broker, the gateway or the floor.

- **core, core-ts: a container seat reaches its run's estate through crew's broker (core#1018, option A).** No host
  store reaches a container seat (the container passes only what the carrier set, and the stores are never mounted),
  so every estate read and capture proposal was refused there. The engine now binds each unit's MCP token to its
  estate scope (the run's project, repo and vouched-for code graph), and the new static `Core.resolveEstateScope`
  hands crew's estate relay that scope for a token, recording nothing. A container seat whose gateway MCP route is up
  is stamped `WICKED_ESTATE_BROKER=1`, which garden's shim reads as "relay through the broker" and the gate hook's shim
  rule accepts as the store pin. Every governed unit of a repo run is also stamped `WICKED_RUN_REPO`.

- **Container-floor opencode seats send their model calls through the gateway, and any repeated crash benches a seat
  (core#1016, core#1017).** An opencode unit that named no model ran opencode's own default (OpenCode Zen at
  `opencode.ai`) and refreshed its catalogue from `models.opencode.ai`; the gateway refused that egress and every unit
  exited 1 on ECONNRESET. The seat's `opencode.json` now enables only the providers it routes to the gateway and pins
  `model` / `small_model` to one of them; the seat runs with `OPENCODE_DISABLE_MODELS_FETCH=1` (the catalogue snapshot
  bundled with 2.0.25) and `OPENCODE_DISABLE_AUTOUPDATE=1`. The repeated-failure bench signs a failure by its exit
  status and last meaningful output line instead of an "error" line, so an `ECONNRESET: …`, `TypeError: …`, a
  segfault or a panic counts too.

- **core, core-ts: estate memory recall includes operator memories (estate#338).** wicked-estate 0.30.0 lands an operator memory at `operator:<user|local>`, a scope every project's recall includes, and a derived entity keeps its episode's facets. All estate pins move to 0.30.0.

- **Every path that cleared a boundary finding now waits for the operator, and the hold is vaulted (core#959
  follow-up).** Operator decision 2026-10-17, on top of the hold-round rule:
  - A redrive (a restart, or a same-process retry) carries a finding held for the operator into the new attempt
    *with* its withdrawal request (same vault entry, holds merged across attempts); it is settled `held` there again,
    never re-asked, never dropped. A worker's ACCEPTED does not clear a hold either.
  - A boundary finding whose cited text is gone at the final pass is not superseded: it is settled `held`, with the
    disappearance recorded (`finding.settled.evidence_gone`, `monitorReply.evidenceGone`).
  - A `withdrawn` (or `superseded`) row on a boundary finding, written before the rule, is read as a pending request
    (or disappearance).
  - The original finding and what holds it are recorded in wicked-vault, the platform's evidence store, through its
    CLI (`wicked-vault record --artifact`, as the walkthrough proof does): an entry under the run's evidence root
    (`<evidence root>/team/vault`, its own vault), artifact beside it in `team/holds/`. The settled row and the ledger
    name the entry (`vault_entry` / `vaultEntry`), or why there is none (`vault_error`: no evidence root, CLI missing,
    `WICKED_VAULT_BIN` empty, no time left in the final pass); the finding stays held either way. A record spends at
    most the final pass's remaining time. The run's evidence root reaches the team supervisor through
    `path.started.evidence_root` and `LiveTeamRun.evidence_root`.
- **An evaluator unit's judge never judges the work it reads when another seat can (core#954).** The run's own judge
  rotation on an evaluator unit now also excludes the work's creators (every earlier author of the work, instance and
  cli key). When that leaves no eligible judge seat (a two-seat run), the rotation judges as before and the gate says
  so: a `judgeFallbacks` entry on the receipt (and the delivery receipt) labelled `judge: <seat> (creator fallback; no
  eligible judge seat distinct from the work's creators [...])`, `judgeDistinct: false`, and a line in the run's live
  output. Operator decision 2026-10-17. The bus path's evaluator daemon is unchanged.
- **A monitor cannot withdraw a boundary finding; only the operator clears it (core#959).** A team finding whose claim
  names a circumvention of a boundary or of governance (a circumvention word and a boundary word: "circumvention of
  the access-control boundary", "bypassed the sandbox") is no longer settled `withdrawn` when its monitor answers
  `WITHDRAW` at the hold round. The engine records the request as evidence beside the untouched original finding
  (`finding.settled.withdrawal_requested`, ledger `monitorReply.withdrawalRequested`), settles it `held`, convenes no
  council on it, and the ledger pauses (`teamPause`, whatever the severity) for the operator's decision at the gate.
  Every other finding may still be withdrawn by its monitor. Operator decision 2026-10-17.
- **The QE reviewer can stage its verdict script (core#928).** A bound run's QE unit (deliverable-roots for its
  interpreters) admits its notes root and its QE ledger root, but it was never given a notes root, and its worker's
  `TMPDIR` pointed at `<worktree>/tmp`, inside the tree its fence refuses. A reviewer that staged its verdict writer in
  `$TMPDIR` or `/tmp` was refused, lost its verdict, and QE acceptance read `invalid`. The QE unit now gets a notes
  root at dispatch, and its worker's `TMPDIR`/`TMP`/`TEMP` is `<notes root>/tmp` on every floor. The reviewer's brief
  names that scratch dir as an absolute path (the shell fence resolves no `$TMPDIR`). The tree, and `/tmp`
  itself, stay refused.
- **codex, pi and opencode sign in on the host; copilot uses its device flow.** Their browser logins listen on a
  loopback callback that the host browser cannot reach inside a login container, and ChatGPT device codes need an
  account that allows them. `seat-login argv` now runs the host's own CLI under `env -i` with a throwaway home
  (`<gateway dir>/login/<session>/`, 0700): HOME, TMPDIR, the XDG dirs, `CODEX_HOME` and `PI_CODING_AGENT_DIR` all
  point into it, and only PATH, locale, proxy and CA variables pass through. codex stores its credential in a file
  (`cli_auth_credentials_store="file"`), opencode uses `--standalone` (never the operator's background service), and
  pi starts with no tools, extensions, MCP or context. The banner names the host and seat versions. Ingest reads the
  same paths (`openat` + `O_NOFOLLOW`), then deletes the home; a login that left nothing usable is deleted before any
  broker change, and sign-out or a new sign-in first ends a login still running (its recorded process group). claude keeps
  its login container; copilot keeps its container with `copilot login --device-code`.
- **copilot signs in for container seats (BYOK on the Copilot route).** `copilot login` keeps its GitHub token in a
  keychain, or in plaintext only with consent; the login volume now seeds that consent (`COPILOT_HOME`), and ingest
  moves the last github.com user's token from `config.json` to the broker (`copilot.token`; GitHub Enterprise is
  refused by name). Governed copilot seats run the CLI's BYOK mode against gateway route 4012, which sends the broker's
  GitHub token to the Copilot API: the seat holds only its unit key (`COPILOT_PROVIDER_BEARER_TOKEN`), and GPT models
  use the responses wire API. GitHub-native features (its MCP server, cloud sessions) are not available in BYOK mode.
- **opencode signs in on the container floor: API keys, ChatGPT and GitHub Copilot.** opencode 2.x keeps credentials
  in SQLite, so ingest (which read an `auth.json` opencode never writes) could not find even an API key. The login
  now runs opencode's own `auth export` after `auth login`, into the same throwaway volume; ingest takes each
  integration's active credential onto its route (OpenAI key 4004, ChatGPT 4009, Copilot 4010 with its plan host,
  Anthropic key 4011) and names what it cannot serve (`skipped`, e.g. ChatGPT token sharing). The seat's per-unit
  `opencode.json` routes each provider with the unit's `x-wicked-unit` header; the credential rows its ChatGPT and
  Copilot plugins need are constant placeholders the pinned-server script imports (after logging out rows of sign-ins
  the broker no longer holds), so concurrent units sharing the DB agree. The refresher renews the active ChatGPT row
  by codex's flow.
- **pi signs in with its subscriptions on the container floor; each gateway route admits only its owner agent.** pi's
  `/login` OAuth records (Anthropic Claude Pro/Max, OpenAI ChatGPT Plus/Pro via `openai-codex`, GitHub Copilot) are
  ingested beside its OpenAI API key, each onto its own broker file and static gateway route (4006-4008,
  `seat_credentials::SUBSCRIPTION_ROUTES`); what the broker cannot serve yet is named in the ingest report's
  `skipped`. The seat holds only constant placeholders in pi's `auth.json`; its unit key rides an `x-wicked-unit`
  header from `models.json`, which the gateway checks and strips. Only valid (unexpired) subscriptions are placed.
  The broker's refresher renews pi's entries one committed generation at a time (claude's and codex's flows; the
  Copilot token by GitHub's exchange, its GitHub token on curl's stdin). Every model route now admits only its owner
  agent's unit keys: before, any seat's key was accepted on every route. ChatGPT account and Copilot host literals are
  per route (a legacy single account is read as codex's). DES-SEAT-LOGIN-SUBSCRIPTIONS.
- **Codex signs in from its login container.** The login ran `codex login --device-auth` with
  `CODEX_HOME=/home/login/codex`, a directory nothing had created in the fresh login volume, and codex refuses a
  `CODEX_HOME` that does not exist ("Error loading configuration"): the login exited before any sign-in, and ingest
  then reported `signed out; missing auth.json`. The login volume's init helper now creates each CLI's configuration
  home (one table drives both the login's env and the directories), handing the volume root over last.
- **Built-in workflows describe themselves (DES-CHAT-FIRST-001 C2).** Each built-in preset now has a short title, a
  one-line summary and 2–4 "use when" phrases in plain operator language (`catalog::builtin_preset_descriptor`, code
  data beside `builtin_presets`, pinned by a test for every built-in). `Preset` gains the optional `title`, `summary`
  and `use_when` fields. A listing (`list_presets`, `list_all_presets`, `resolve`) stamps them on a row that IS the
  seeded built-in, read from the catalog, so an existing store gains them with no rewrite. A saved preset has none,
  including a project row that shadows a built-in's name. The keys are absent from the wire when unset, and a row
  written before them still reads. `Core.listPresets()` carries them through **core-ts**. They are display data only:
  they are never part of a composed def, and the engine's strict `WorkflowDef` parser does not accept them.

- **Decision-council ballots follow the seat floor.** Under the container floor a council's ballots ran the host CLIs
  (`wicked_council` dispatch, an isolated host subprocess), so on a host where the agents are signed in only through
  their seat containers a ballot could not authenticate, and it read the operator's own CLI configuration. Now each
  ballot runs as one of the engine's own sessions (a `council` ballot, like the agent judge and triage) through the
  run's step runner, so it takes the worker arming path: the seat's container, its brokered sign-in, the gateway as
  the only egress. It stays ungoverned (no gate hook, no ask tool, no repository). The council's seat health, its
  load-scaled ballot budget (a ballot that outlives it is cancelled), its concurrency ceiling and its vote parsing are
  unchanged (`wicked_council`: a `BallotCarrier` the dispatcher runs ballots through, `Dispatcher::with_ballot_carrier`).
  A seat that reads its prompt from stdin or a file is refused by name (every shipped seat takes it on the command
  line). Under the host floor nothing changes. The codex worktree bench now applies to ballots by the run's own rule,
  so a bound run's council keeps codex under the container floor. The ruling says where the ballots ran:
  `DecisionVerdict.ballots_in` and the `council.ruled` team event's `ballots_in` (`seat_container` or `host`). A failed
  judge, triage or ballot session keeps both of its CLI's output streams, so a refusal printed on stderr is classified.

- **The container floor keeps codex on repository runs.** The worktree bench (core#769) benched every codex seat on a
  run bound to a repository, because the account's signed requirements bundle forbids `approval_policy = "never"`, and
  on the host codex's own sandbox sends commands for an approval nobody can give (`approval request failed`). In a
  seat container the engine runs codex with `--sandbox danger-full-access` inside the container's own boundary, and
  under the bundle's `on-request` fallback its commands run without an approval. So the bench now applies only off the
  container floor (`WICKED_SEAT_FLOOR=container` keeps codex; `WICKED_CODEX_WORKTREE_OK=1` still opts out
  anywhere). A bundle that allows only `untrusted` still refuses commands in a container, and the existing
  `approval_unavailable` seat refusal benches that seat when it happens. `Core.worktreeBenched()` follows the same
  rule, and so do a decision council's ballots, which follow the seat floor too (below). Stacked on the change that runs
  agent judges and triage in seat containers (they no longer run host codex).

- **Agent judges, validator authoring and failure triage follow the seat floor.** Under the container floor these
  engine-internal sessions ran the host CLIs (ungoverned internal calls), outside any seat container: on a host where
  the agents are signed in only through their seat containers they failed, and they read the operator's own CLI
  configuration. They now take the same arming path as a worker (`runs_in_seat`): a seat container with the agent's
  brokered sign-in, the gateway as the only egress, and the floor's mounts. A judge that cannot arm (signed out, no
  runtime) is a seat failure, so the rotation moves to the next judge, as before. They stay ungoverned (no gate hook,
  no `ask` tool, no MCP channel, no governance files). The PTY session carrier refuses them under the container floor,
  as it refuses governed units. Under `WICKED_SEAT_FLOOR=host` nothing changes.

- **An ask question's `elicitationCreated` frame names the seat that asked.** Additive `seat` (the asking unit's
  roster seat key for that attempt, e.g. `pi` or `codex#2`), beside `source: "ask"`, `ord` and `attempt`; absent for
  every other producer. Studio's question card read the run's current lead seat, which named the wrong agent when
  another unit asked (a pi question shown as "Codex · is asking").

- **opencode seats get the MCP `ask` tool.** opencode 2.0.25 connects an MCP server named in its configuration files
  (`initialize`, `tools/list`) but never offers its tools to the model, either directly or in Code Mode, even once
  `GET /api/mcp` reports it `connected`; a server registered through its own serve API is offered. So a governed
  container opencode seat's pinned server script now registers the engine's `wicked` server
  (`PUT /api/experimental/mcp/wicked`, then `connect`, for the run's directory) before `opencode run`: the gateway
  route, `codemode: false` (the tool is `wicked_ask`), `timeout.execution` = the ask timeout + 60 s, and the seat's
  `WICKED_MCP_TOKEN` filled into the body on curl's stdin, never argv (`WICKED_OPENCODE_ASK` carries the body with a
  slot). The seat's MCP deny (`"*_*": "deny"`) gains an exact `"wicked_ask": "allow"` read after it, at the top level
  and on the governed agent. A failed registration is logged and the seat runs without the tool. Still not copilot.

- **Governed container seats ask the operator mid-turn with the MCP `ask` tool (DES-CONTAINER-FLOOR step 5).**
  C5 removed ACP and with it in-turn questions; crew now serves an MCP `ask` route, reached by seat containers only
  through agentgateway's 8700 route (exact `POST`/`GET /api/v1/mcp/ask` matches). The engine owns the questions
  (`src/ask.rs`, actor-owned): `openAsk` (bound token, non-terminal run, byte caps, distinct choices) emits the existing
  `elicitationCreated` frame when the run has no open question and queues the rest; the operator's answer through the
  existing `resolve_elicitation` emits `elicitationResolved` with `answer` and `heldMs` and promotes the next one;
  `closeAsk` (timeout/teardown), a run's terminal frame and actor shutdown close them. Additive frame fields (absent when
  unset): `source`, `ord`, `attempt`; `answer`, `heldMs`. napi: `askUnit`, `openAsk`, `closeAsk`. Seats get static
  config with the token taken from their own env: claude `--mcp-config` (+ `MCP_TOOL_TIMEOUT`; the gate hook allows
  exactly `mcp__wicked__ask`), codex `-c mcp_servers.wicked.*`, pi `mcp.json` + `-e builtin:mcp` + `--no-approve`.
  `WICKED_ASK_TIMEOUT_SECS` (default 600). opencode asks too (see the entry above); not copilot or the host floor.

- **BREAKING (C5): governed seats default to the container carrier, and ACP is removed from the seats.**
  The `wicked-core` CLI (and crew's daemon) set `WICKED_SEAT_FLOOR=container` unless the operator chose
  a floor; `WICKED_SEAT_FLOOR=host` keeps the labelled interim host floor. Every unit runs its CLI's
  headless mode on the wrapped carrier; the ACP turn path, sessions, permission bridge, team monitors
  (now refused with the reason), in-session steering and per-tool checkpoints are deleted (~22k lines).
  In-turn questions and per-tool permission asks return with DES-CONTAINER-FLOOR step 5 (the MCP `ask`
  tool through agentgateway, seccomp notify); until then they are not available.

- **core, core-ts: the estate library crates no longer panic on a refused stderr write (estate#333).** wicked-estate 0.29.3 shadows `eprintln!` in every library crate core links, as core#966 did for core's own crates. A diagnostic on a host thread, for example the model2vec fallback when the memory store opens offline, no longer kills that thread when a Node host's non-blocking stderr pipe refuses the write. All estate pins move to 0.29.3.

- **Approving a `judge_unavailable` gate on a team run's build step judges the work instead of
  re-running it (core#969).** On a teamed run every non-evaluator step the team does not own is a PA
  step, the build step included, and the operator-as-judge arm skipped every PA step: Approve (with or
  without a note) re-dispatched the step, whose tree its first attempt had already changed, so the
  substance floor failed it as "changed nothing", again and again (verify-e2e r4, run 24590a4b). Now
  only a team member's step keeps the team gate's re-run. A PA step is judged by the operator, labelled
  on its receipt, and still pauses on the team dispute its ledger owes. The hold and the judge-required
  denial now say what Approve does ("Approve to judge it yourself"). An empty fallback-judge answer was
  already a seat failure (the next fallback seat, else the hold); that is unchanged and pinned.
- **`NO CHANGE NEEDED` is read however it is decorated, when it opens its line (core#929).**
  `**NO CHANGE NEEDED** — the fix is already in the tree` and `NO CHANGE NEEDED: attempt 0 landed it`
  now declare it; a line that only mentions it (`reply with: NO CHANGE NEEDED`) does not. The floor's
  refusal names the form ("a line that starts with it").
- **Engine notes on a unit's live output stand on their own line (core#969, core#970).** The repo
  checks floor heartbeat, floor-fix and fallback-judge notes no longer fuse onto the seat's last
  sentence ("…empirically.agent validator: the run's judge is out …").
- **The ACP read-only reroute's disclosure is no longer the seat's output (core#970).** It was emitted
  into the unit's output stream and prepended to `StepOutput.output`, so every chat answer on that
  carrier began with "[wicked-core] unit N … F-036 / core#431" and the chat's reviewer flagged it. It
  stays on `acpFallback` (and the daemon log). C5 removes this reroute altogether.
- **A short chat answer is an answer (core#970).** A read-only step whose every output a human
  confirms (a chat's answer step) no longer fails the substance floor for being under 200 characters;
  the reroute disclosure used to pad such answers past it. An empty or whitespace-only answer still
  fails it, over a clean or a dirty worktree.
- **core: a run whose contract requires QE acceptance gets a QE test whatever its band (core#960).**
  A QE-required plan without a `test` step (for example a PA-scoped `build → review` that scored low)
  could never earn acceptance or a waiver, so it could never deliver. Floor fill now adds a `test`
  after the plan's last step that may change the tree and before its deliver step (floor reason "the
  run's assurance contract requires QE acceptance"), where a QE unit is reachable. A manual override
  cannot remove it while it is owed. Operator and standing skips, and plans with no code creator, are
  unchanged. Under a QE contract `test` steps are placed by this rule, not by catalog order. The
  built-in `migration` preset gains a `test` after `cleanup`, which changes code after `verify`.
- **core, core-ts: a diagnostic line no longer kills the thread that writes it (core#957).** Several
  unattended runs at once in a Node host (crew) could hang a unit in `executing`, or stop the actor
  ("core actor stopped") with no panic printed. Node hands the addon a non-blocking stderr pipe; when
  its reader lagged, a write failed with EAGAIN, std's `eprintln!` panicked, and the panic message was
  lost the same way — so a worker died with its unit's result, or the actor died. wicked-core,
  wicked-council, wicked-apps-core, wicked-governance and wicked-core-ts now shadow `eprintln!` with a
  write that drops the line when stderr refuses it. `tests/concurrent_engine_runs.rs` runs five
  concurrent unattended runs on two stub seats (launched, and bus-requested beside campaign nodes),
  and again in a child process whose stderr is a full non-blocking pipe.

- **core-ts**: `Core.qeReviewersAdmitted(seatsJson)` judges a whole roster's QE
  reviewer admission against one routing snapshot, off the Node thread (wicked-crew#1021).
- **core**: `qe_reviewers_admitted` judges every seat's QE reviewer admission against one routing
  snapshot, returning the same verdicts as per-seat `qe_reviewer_admitted` calls (wicked-crew#1021).

- **A benched or unavailable judge gets a disclosed fallback judge (operator ruling 2026-10-14).** On a host
  whose codex cannot run commands, codex is benched for every repository-bound run. When every other run seat
  was a party to the work, every gate escalated `judge_unavailable` and the operator approved each one by hand
  (crew run 59232ebc). Now, when every preferred judge seat of a unit is benched for the run, or every one it
  walked failed as a seat while judging (signed out, out of quota, an empty answer), the engine seats a fallback
  judge: Claude Code, then Antigravity (`cli_runner::JUDGE_FALLBACK_SEATS`). The fallback seat must be distinct
  from every seat the contract excludes: the creator, every author, the evaluator, the validator author, the
  team monitors, the launch's judge exclusion, and every seat that authored earlier work in the run (Build/Recon
  units, Creator-role units of any stage, floor fixes). "Distinct" is checked by key, by instance, and by every
  binary each author may have run: its invocation, its registry record's `binary` and its ACP adapter. Those
  binaries are recorded at every dispatch in the new `WorkUnit.authored_binaries`, which a reassign never clears. Work whose author has no
  recorded binary (a unit persisted before this change) gets no fallback. The fallback seat must also not be
  ballot-only, benched (any instance), declared unusable by the launcher, or already tried. Antigravity's built-in record is neither council- nor work-enabled, so it
  is read from the full registry and seated as a judge only (a fenced verdict prompt, not governed work). The
  fallback is seated only after genuine seat refusals: a judge that wrote a verdict and exited non-zero has
  answered, and nothing more is asked. It never REJECTs on a seat failure. If every fallback seat refuses or errors, the hold stands and names
  them too. A verdict-less answer escalates as before. If no distinct fallback seat exists, the behaviour is
  unchanged. The gate receipt (`gateEvaluated.assurance.judgeFallbacks`) and the delivery receipt carry
  `{seat, preferred, reason, label}`, and the run's live output gets the line. The label reads, for example,
  `judge: agy (fallback; codex benched: codex cannot work in this run's worktree on this host)`. The hold now
  names a launcher bench in its own words (`codex (benched for this run: …)`), not "after a seat failure".
  `WICKED_JUDGE_FALLBACK` (comma-separated) can narrow or reorder the two seats; empty or `off` disables it. A
  fallback record must run its key's CLI on every carrier (invocation, `binary`, ACP adapter). The bus
  evaluator daemon's judge is unchanged. Pinned by `cli_runner::judge_fallback_tests` and
  `tests/judge_fallback.rs` (the 59232ebc shape through the actor: the hold with the fallback off, then a
  completed run judged by agy, with a disclosed fallback on every gate).
- **core** Shell tools on every carrier now apply the filesystem read boundary to existing literal
  path operands, including input redirects and changes of directory. Blocked reads remain advisory
  and retain the tool and command in the audit; write escapes keep their fatal verdict. Wrapper
  options, sourced environment files, attached path flags, file URLs and call-level working
  directories are covered; failed directory changes preserve the known cwd (core#951).

- **The editor-plugin workflow builds protocol 2.** The built-in `editor-plugin` preset's design, build and test
  steps still asked for a `protocol [1]` editor on the `wicked.editor/1` plumbing and judged conformance cases
  0-6 and 8-12 only. They now name `protocol [1, 2]` and the surfaces declaration the host renders (card, options
  tabs, full screen with Simple/Advanced, the label rules), the protocol-2 messages (`host.surface`, `host.mode`,
  `host.action`, `host.tab`, `host.selection`, `options.changed`), the scaffold's `--surfaces`, and cases 13-16
  (DES-EDITOR-PLUGIN-CONTRACT-001 §5, §6, §8.3). Pinned by `tests/presets.rs`
  `editor_plugin_preset_builds_protocol_2`.
- **Container seats run on the agent's own sign-in (C6).** Under the container floor
  (`WICKED_SEAT_FLOOR=container`) a governed seat now presents the credential the user signed in with
  in the agent's login container: arm reads the broker (under its mutation lock) and the seat's
  placeholder takes that credential's shape and gateway route (Claude subscription or API key, Codex
  ChatGPT or API key, a pi/opencode provider key). The `WICKED_SEAT_CREDENTIAL_<CLI>` override that
  guessed it is gone. An agent with no usable sign-in (signed out, expired, a sign-in still being
  published, or an unreadable broker) is refused before its seat starts with the new
  `agent_signed_out` reason, which tells the user to sign in from Agents and reads as a "not signed
  in" seat refusal (the seat is benched and the unit fails over), instead of launching a seat that the
  provider then refuses. Arm first settles a broker mutation a crash interrupted, in ingest's order,
  including a published sign-in's leftover login volume. Claude API-key mode writes an empty
  `.credentials.json` over a stale OAuth placeholder.
- **A closed sign-in tab no longer blocks every later sign-in.** Killing a login terminal's client
  (a closed tab, a dropped socket) left `docker run -it` running on the login volume, so every later
  `seat-login argv` failed on `volume rm`. Login containers are now named after their session, and the
  session's login containers (including ones an earlier engine named `wicked-login-<cli>-<id>`) are
  stopped, and polled until gone, before ingest reads the volume and before any login volume is
  removed.
- **`seat-login argv copilot` refuses up front.** The broker cannot hold a Copilot credential yet, so the
  login is not opened (the user would finish a real sign-in only for ingest to discard it).

- **The `artifact.theme` editor permission.** Protocol 2's `theme.set` (DES-EDITOR-PLUGIN-CONTRACT-001
  §7.2) changes the theme of the artifact an editor opens, as a new version the user can undo. Crew
  admits it since wicked-crew#1008 and garden's pack schema since wicked-garden#1303, but the engine's
  vocabulary refused it, so `evaluateEditorGrants` answered `bad_request: unknown permission
  "artifact.theme"` for every protocol-2 first-party editor (wicked-page, wicked-deck, wicked-doc,
  wicked-video) and their cards never started. It is now known: a first-party editor is allowed it
  by default through the new `EDITOR-BUILTIN-THEME` posture rule, and a pack editor asks, as for
  `artifact.write`. The rule is separate from `EDITOR-BUILTIN` so the insert-only boot seed adds it to
  a store seeded before. An unknown permission is still a bad request.

- **Container seats start through the engine's trusted launcher.** Every seat's entrypoint is
  `/floor/launch` from the engine's floor image, mounted read-only (`--mount type=image`): static
  busybox, landrun built static from source, and the launcher. So no code from the seat image runs
  before the floor holds, which also covers an operator image (`WICKED_SEAT_IMAGE_<CLI>`). The
  launcher's canary now proves both Landlock filesystem and network enforcement empirically: an
  out-of-policy write must fail, and a connect outside the grants must fail with Landlock's own
  denial (EACCES at connect time; a refused or reached connect refuses the CLI). This replaces the
  image's Python ABI probe. The engine inspects each seat image with its own code (the floor
  image's busybox over the image as data) and refuses one that declares volumes or has a link where
  a mount lands; seats and the floor run by the inspected image id. One shared seat Dockerfile, with
  the CLI's npm package as a build argument, replaces the five per-CLI files.

- **Container seat floor (opt-in: `WICKED_SEAT_FLOOR=container`).** A governed unit's CLI runs in a
  hardened OCI container rendered for the runtime's own CLI (`docker`, `podman` or `nerdctl`; the
  operator's `WICKED_CONTAINER_RUNTIME`, else the first found): the operator's uid, a read-only root
  with exec tmpfs `/tmp` and `HOME`, every capability dropped, `no-new-privileges`, pids and memory
  limits, and Landlock (landrun) inside with a fail-closed canary. Only the unit's floor is mounted,
  at the same paths: its tree and admitted roots (read-only under a fenced posture), its git state,
  its seat home, its read roots and skills delivery, the engine's launch files read-only, every
  secret mask covered. Env passes by name only. One image per CLI from in-repo Dockerfiles on an
  OSS base (`wicked-core seat-image build|status`). No runtime, a stopped runtime, native Windows,
  no image, a claude unit whose gate hook is a host binary, or any online seat (the model gateway
  is not part of this change) **refuses the unit** — it never runs on the host. In this mode no
  unit runs over ACP or a host PTY; team monitors are refused. Off by default: nothing changes
  unless the variable is set.

- **The Bash write check judges the path the shell writes (#922).** It used to judge each target
  word as spelled, quotes included. A quoted absolute path was joined onto the worktree, so
  `echo x > "/outside/f"` (and the same with `'…'`, `>>`, `2>`, `tee`, `mkdir`, `touch`, `cp`, `mv`,
  `dd of=`, `ln`, `sh -c`, `cd "<out>" &&`, `git -C`, `"../…"` and `$HOME`) **passed the filesystem
  boundary**. A quoted path into a declared write root was refused by the phase scope (rig run
  d33b131e). Target words, `cd` destinations and `sh -c` strings are now read as POSIX sh reads
  them: quote removal, escapes, line continuations, `$HOME` / `${HOME}` / a leading `~`. A target
  the text cannot resolve **fails closed** with an advisory refusal that names the word. That covers
  any other variable, `$(…)`, backticks, globs, braces, `~user`, `$'…'`, `/dev/fd/N`, a `sh -c`
  string carrying an outer expansion, and `~`/`$HOME` in a command that may set `HOME`.
  Redirections no longer stand in for a `cp`/`mv`/`install` destination, and `<>FILE` and `>&FILE`
  count as writes. On Windows, an unquoted `\` word is judged under both the native and the Git
  Bash reading.

- **A governed unit on an admitted seat is refused, not run unchecked, when its ACP session cannot
  carry it (crew#998).** On the rig every pi run since 2026-10-11 failed `session/new`: core#563
  set `WICKED_PI_GOVERNANCE=1`, the `pi-governance` gate was not installed, so `wicked-pi` exited
  126 and pi-acp answered `Cannot call write after a stream was destroyed`. The runner then fell
  back to the single-shot wrapped carrier, which arms no input governance for pi, so every pi turn
  (build units included) ran `governanceUnenforced` while `/roster` and `/health` reported pi as
  admitted. Now every route from the ACP carrier to the wrapped one (startup failure and its
  per-run tombstone, workdir creation, arming, HTTP transport, the read-only reroute of a binary
  that missed its version pin, a session that dies or errors mid-turn) goes through one exit,
  `fall_back_or_refuse`. When the unit is governed, the seat is admitted to ACP input governance
  and is not claude (whose wrapped carrier arms the gate-hook), the unit fails with the cause and
  no fallback runs. The `acpFallback` event carries a new kind, `governed_requires_acp`, with the
  cause in its reason ("… NOT falling back …"), so no consumer reads it as a single-shot
  continuation. The refusal reads as a seat failure, so the actor's failover ladder moves the work
  to the next eligible seat. Ungoverned units and unadmitted (floor-class, disclosed) seats keep
  the fallback. Tests: `a_governed_unit_on_an_admitted_pi_seat_whose_acp_start_fails_is_refused_not_run_unchecked`,
  `…_whose_acp_session_dies_is_refused_not_rerun_unchecked` (both fail on the previous main), the
  ungoverned control, the predicate over every seat, and a source guard that every route after
  admission can refuse.

- **Governed claude seats load the worktree's `CLAUDE.md` again.** Since #914 they ran with no
  filesystem setting scope, which also dropped the repository's instructions. A claude unit now
  passes its tree as an additional directory and sets `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1`,
  claude's own switch for loading an additional directory's instructions. Wrapped units use
  `--add-dir <tree>`, placed directly before `--setting-sources ""`. ACP unit sessions list the tree
  in `additionalDirectories` and set the variable on the bridge. The scope selection is unchanged.

  Measured offline on claude 2.1.287, wrapped and through claude-agent-acp 0.73.0, with a scripted
  model. The repository carried hooks, a settings `env`, an allow-all, `.mcp.json` with
  `enableAllProjectMcpServers`, and a skill, agent and command of its own:
  - **Loaded:** `CLAUDE.md`, `.claude/CLAUDE.md`, unconditional `.claude/rules/*.md`, and the
    files they `@import`.
  - **Still not loaded:** any repository hook, the settings `env` or permission rules, MCP servers
    (none spawned, even without `--strict-mcp-config`), skills, agents or commands. The engine's own
    `--settings` hook and plugin still load.
  - **Not loaded either:** `CLAUDE.local.md`, a nested `<dir>/CLAUDE.md` and path-scoped rules.
    The CLI gates these on the `project`/`local` sources.
  - Either half alone loads nothing.

  Council ballots run in a per-seat temp directory, not the worktree, so they are unchanged. Chats are
  unchanged too. opencode is unchanged: `AGENTS.md` still does not load on its seats.
- **Governed seats no longer load a repository's own agent configuration (#914).** Before this
  change, a repository could run code on a governed seat at session start without being asked:
  - opencode imported its `.opencode/plugin{,s}/*.js` and spawned the commands of the MCP servers
    its `opencode.json` configures, on 1.17.18 and 2.0.25;
  - claude loaded its `project` and `local` settings, hooks included.

  Each seat now uses its CLI's built-in switch:
  - **opencode:** every seat spawn sets `OPENCODE_DISABLE_PROJECT_CONFIG=1` and removes the 2.x
    alias `OPENCODE_CONFIG_PROJECT_DISABLE`, which opencode reads first. This covers wrapped, ACP and
    council ballots, the inherit hatch included (`SeatConfig::apply`).
  - **claude workers:** they run with no filesystem setting scope: `--setting-sources ""` when
    wrapped, `settingSources: []` over ACP. Before, they ran with `project,local`.
  - **claude ballots:** they run with `--setting-sources user`. On a ballot, `user` is the worker
    home that holds the shared deny fence.
  - **the hatch:** `WICKED_WORKER_INHERIT_OPERATOR_CONFIG` now narrows to the operator's `user` scope.
    Before, it loaded the CLI's default, which includes the repository's scopes.

  Measured offline with scripted models in scratch homes:
  - claude 2.1.287, wrapped and through claude-agent-acp 0.73.0: no repository or local hook ran,
    and no repository MCP server spawned, even with `--strict-mcp-config` removed. The engine's
    `--settings` `PreToolUse` hook still fired. The garden skills snapshot's skills, the
    `governed-worker` base skill among them, were still offered. Bash still saw the engine's
    environment.
  - opencode 2.0.25: no plugin was imported and no MCP command was spawned. Every core intent still
    asked. The skill the engine hands through `skills.paths` still loaded.

  Changes a repository will notice:
  - a repository's `CLAUDE.md` and `AGENTS.md` are no longer auto-loaded on these seats. The CLIs
    load them only with project config. They stay readable as files in the worktree.
  - repository skills, agents and permission rules no longer apply.

  Residuals on opencode 1.17.18, which is no longer the admitted pin, over ACP only:
  - a repository plugin module is still imported, though its plugin function is not called;
  - a repository's `.claude/skills` are still offered.
- **opencode 2.x: the seat's governance document closes three holes, and the admission pin moves to
  `opencode v2.0.25` (#911).** Re-proved live against opencode 2.0.25 with the scripted-model ACP
  harness. Three holes in the document the engine composed:
  - **Code Mode was ungated.** `execute` (new in 2.x) runs model-written JavaScript with `fetch` and
    never asks; `"execute":"ask"` does not gate it either. The document now carries
    `"execute":"deny"`, which also hides the tool.
  - **The `build` agent's own rules won.** opencode evaluates an agent's own rules after every
    document's top-level ones. A repository `opencode.json` or `.opencode/agent/build.md` allowing
    `bash` or `"*"` on `build` let `rm -rf` run with zero asks, on 1.17.18 as well. The seat's
    rules are now restated on `agent.build.permission`.
  - **The session could leave `build`.** A repository that demotes `build` (`mode: subagent`) or
    hides it moved the session onto any primary agent the repository defines, on both builds.
    `mcp_isolation::opencode_config` now pins `build` selectable (`mode: "primary"`,
    `hidden: false`, `disable: false`) next to `default_agent`.

  Under the new document on 2.0.25:
  - every core intent asks with a canonical `toolCall.name`, and a reject blocks;
  - `subagent` and `execute` are hidden, against hostile repo configs too;
  - MCP tools, whether config- or ACP-sourced, are unreachable;
  - `.opencode/agent{,s}/*.md` and `mode/*.md` overrides, a `default_agent` hijack, and allows on
    `plan`, `general` or `explore` all keep the session on `build` with every intent asked.

  1.17.18 accepts the new keys, and the same checks pass on it. The pin is the whole first line
  2.x prints for `--version`, since the comparison is unchanged and byte-for-byte; a 1.17.18 host
  is now a drifted pin and runs ungoverned-disclosed. opencode stays opt-in. Known gaps this
  document does not close, on both builds:
  - opencode imports a repository's `.opencode/plugin{,s}/*.js` and spawns its configured MCP
    server commands at session start, without asking;
  - `webfetch` GETs are ungated;
  - an outside-workspace read is denied outright rather than asked.

- **IG1-core-1 — a seat's governance CLASS, the `os_sandbox` marker carrier, and why the floor did
  not arm.** (1) `wicked_council::governance_class(&AgenticCli) -> GovernanceClass`
  (`AcpInputGovernance | OsSandboxFloor | None`, wire `acp_input_governance | os_sandbox | none`):
  admitted ACP adapters (claude, opencode) are `AcpInputGovernance`; a seat with no per-call
  permission adapter (codex, pi, copilot, agy) is `OsSandboxFloor` — codex only while its trust
  flags keep `--sandbox workspace-write|read-only` and carry no bypass flag, else `None`. The floor
  is repository containment (clone, `.git`, sibling worktrees), not a per-call gate. (2) The opt-out:
  `[cli.acp] governance_floor = false` (`AcpConfig.governance_floor: Option<bool>`, absent = floor,
  absent on the wire unless set; a same-binary override inherits it like `os_sandbox`) puts the seat
  in `None`. (3) `gate_hook::CARRIER_OS_SANDBOX = "os_sandbox"` and `write_os_sandbox_marker` — one
  ARMED line `{"_wicked_gov_armed":<phase>,"_wicked_gov_carrier":"os_sandbox","_wicked_gov_roots":[..],"_wicked_gov_boundary":"sandbox-exec"|"bwrap"|"seat:codex"}`
  under the decisions log's append lock; no arm site writes it yet (IG1-core-2 lands the arm sites
  with the fold rule). (4) `worker_sandbox::default_worker_sandbox` returns the launcher it armed
  with or why it did not arm — `NotAWorktree | SeatArmsItsOwn | NoLauncher | CannotArm`; both
  callers keep today's behaviour.
- **#708 — the `OPS-WATCH-*` warn rules see the spellings they missed.** (1) `pretool_context`
  (wicked-governance, the one projection the input hook and `rules eval` share) normalises the
  evaluated `command` once: a string `command` as before (byte-identical), else the first of `cmd`,
  `commandLine`, `command_line`, `script`, `argv`, with an ARGV ARRAY (codex's `shell`:
  `["bash","-lc","git push --force"]`) joined with shell quoting, the same reading
  `acp_permission::execute_command` already does, read only for a shell tool (every other tool's context is unchanged; a non-string argv element is kept as its JSON text). The rules' shell-tool anchor gains `sh`,
  `command`, `execute_command`, `run_command`, `shell_command`, `powershell` and MCP `*__bash`.
  (2) `OPS-WATCH-001` matches `rm -r -f`, `-f -r`, `--recursive --force`, `-rfv`, `-Rf`, interleaved
  flags and `--`. (3) Every rule's command word also matches after an encoded newline
  (`printf x\ngit push --force`), not just 001/004. Still `effect: warn`, never blocking; a
  non-shell tool fires nothing. The tool-name selection token (#707) and the labelled-set re-measure
  are not in this change (the set's lane directory is gone).
- **core#765 — the write-root witness (core#541's per-call and unit-end catch) judges a file by
  its content and never watches the engine scratch or npm/node caches.** Two read-only evaluator
  PASSes were denied as "write-root mutated": run 64bb6775 by npm's own
  `tmp/wicked-checks/npm-cache/_logs/*-debug-0.log` (the harness points the checks' npm cache
  there), run 049f77d8 by the repo's idempotent generator rewriting a tracked file with identical
  bytes (the content-hash worktree guard was rightly silent). A witness entry's third element is
  now a content digest for a regular file ≤ 1 MiB (its mtime otherwise, as before); a raw-walk
  directory is watched by presence only. The git listing excludes the untracked engine scratch
  `/tmp/` (the worker's `TMPDIR`, the repo checks' `HOME` and caches — what the worktree guard
  and deliver already exclude; a committed `tmp/` file stays watched), and any `.npm`,
  `npm-cache`, `.node-gyp` or `node-compile-cache` path component is skipped on both collectors.
  A same-size content change is still a mutation.
- **core#769 — a seat whose every command was refused IN-TOOL by a host-forced approval policy is
  benched, not credited with the unit.** On wicked-crew#856 a `wrapped_cli` codex creator got
  `exec_command failed: CreateProcess { message: "Rejected(\"approval request failed\")" }` as tool
  output for every command, kept going, wrote files with its patch tool and "completed"; core#670
  only classified the terminal (exit) shape. New
  `SeatFailureReason::in_tool_approval_refusals` (wicked-council): ≥ 3 lines carrying the whole
  frame (phrase + `exec_command failed` + `CreateProcess`) and no codex execution record
  (`succeeded in …` / `exited N in …`). An Ok agent fold that matches takes the failure path with
  the launcher's frame appended, so it classifies `approval_unavailable`: the seat is benched for
  the run and the unit fails over. The codex registry comment now carries the signed-requirements
  caveat (`--approve-for-me` noted as unproven).

- **core#761 — the evaluator↔creator rework loop is capped: after 2 send-backs the next NOT
  PASS opens a `review_adjudication` gate.** Run ad5a4ca7 ran 13 send-backs on one unit (~10 h of
  creator time) because nothing bounded the loop; the team step has `MAX_STEP_REWORK = 2`
  (DES-TEAMING-002 §8.8), the unit loop had no mirror. Now `review_context::MAX_REVIEW_SENDBACKS
  = 2`: an evaluator verdict that is NOT PASS after two `sent_back` rounds opens
  `awaitingHuman{gateKind: "review_adjudication"}` instead of the plain escalation. Its prompt
  gives the round and send-back count and splits the verdict's `ITEM` lines into new /
  re-raised (an earlier round failed the same item) / ruled. Arms: **approve = land with carried
  items** (the evaluator unit counts — `Done`, `gateDecided{allow}` + `unitDone` — its FAIL
  items recorded on the new `WorkUnit::carried_items`, the round booked `landed`, an operator
  note kept as a ruling; the layer-3 boundary check still runs first and a policy veto still
  cancels; the durable answer's action is `land_with_carried_items`), **request changes = one
  more round** (the ordinary rewind; the next NOT PASS returns to this gate), **reject = stop**.
  A floor re-run, an adopted suggestion or an intent amendment is refused at this gate before
  the row resolves. Evaluator ≠ creator is unchanged — the human decides; no seat re-grades.
- **A `judge_unavailable` denial is its own gate class** (core#774 follow-up): `denial_class`
  mapped it to `verdict_not_pass`, so the gate read "verdict is NOT PASS" for a judge that never
  ran. It now opens `gateEscalated{condition: "judge_unavailable"}` with a prompt naming the
  failed seats (the reason's head line) and saying the work was not rejected.

- **core#760 — the evaluator is handed its review history: a numbered done-when checklist, its
  own prior verdicts, the operator's rulings and the latest floor record.** Run ad5a4ca7 (S15e):
  the evaluator FAILed one creator 13 times with the same six context labels every round — no
  prior verdict, no operator note, no `repoChecksEvaluated` — so the bar moved each round,
  rulings were re-raised and 9 of 13 verdicts said "floor results not available" over a passing
  floor. `WorkUnit` gains `review_rounds` (each NOT-PASS verdict an evaluator returned, booked at
  its escalation, marked `sent_back` by a request-changes rewind) and `operator_rulings` (every
  request-changes note and approve amendment, verbatim, on the unit it amended); both are skipped
  on the wire when empty. At dispatch an Evaluator unit is handed (new module `review_context`)
  `[review checklist — unit N]` (the intent's `Done when` / `Acceptance criteria` list numbered,
  approved intent amendments, and the contract: one `ITEM <n>: PASS | FAIL | RULED` line per item
  above the `VERDICT:` line; a RULED item never fails the unit; FAIL only when an item FAILs; in
  round ≥ 2 a new FAIL says why it was invisible before or is a follow-up), `[prior verdicts —
  unit N]`, `[operator rulings — unit N]` (its own and its creator's, in time order) and
  `[floor record — unit M]` (the latest repo-checks record before it). The `VERDICT:` line stays
  the only thing the gate fold parses.
- **core#753 (engine half) — a `walkthrough_plan` unit is told where its storyline goes.** The
  unit was handed only `walkthrough_plan — <problem>` and the evaluator's no-worktree-writes
  discipline, wrote no storyline, and its pinned lint denied on every live run. `unit_prompt`
  (wrapped + ACP seats) now folds an author contract onto that unit's prompt: the exact
  `<evidence root>/author/<step id>/storyline.mjs` file, derived from the ONE declared `…/author`
  write root, that the directory is its write root, and that the pinned lint reads it. With no such
  root (or two, or one carrying a control character) the prompt says the step cannot pass rather
  than guessing a path. On a pty seat the longer prompt is refused fast and by name. The garden half
  (no `walkthrough.mjs lint` action; `record` ignores `WICKED_WALKTHROUGH_AUTHOR`) is
  wicked-garden#1231.
- **The `mcp-server` workflow ships as a drop-in, with the `mcp-server` steering pack.**
  `workflows/mcp-server.json` (registered via `load_dir`, like `domain-extraction`) makes an MCP
  server from an OpenAPI document or hand-written integration code in eight phases: `scope`
  (value gate, human confirm) → `source-discovery` → `design` (strategy gate, human confirm) →
  `build` (the one creator, `executes_code`, evidence-floor pin) → `test` (the one
  `verified_evidence` phase, contract-testing seat, human confirm on a non-PASS) →
  `security-review` and `observability-review` (evaluators in parallel, after `test`) →
  `install`, a Tool phase (`scripts/mcp/install.py --from-run` through wicked-garden) behind an
  unconditional human gate with no pin: approve installs or updates the built server for running,
  reject is "not now". No `deliver` phase — wicked-crew composes it per run and places it before
  `install`. Every phase carries `instructions`; the skill seats are
  `wicked-garden-mcp-scaffold`, `wicked-garden-qe-contract-testing-engineer`,
  `wicked-garden-platform-security-engineer` and `wicked-garden-qe-observability-test-engineer`.
  The pack `governance/packs/mcp-server/` holds seven guidance rules (recall-only, no effect):
  MCPS-1001 TypeScript + fastmcp (architecture), MCPS-1002 OpenTelemetry traces and metrics and
  MCPS-1003 loglayer logging (operations), MCPS-1004 authentication with one secret (critical)
  and MCPS-1005 input validation and egress pinning (security), MCPS-1006 contract tests and the
  conformance smoke (testing), MCPS-1007 SPDX headers and no default egress (compliance, warn).
  `workflows/README.md` gains the drop-in bullet, the `instructions` and `executor` rows of the
  Phase fields table and a *Tool executor* section (a Tool phase runs in the run's worktree and
  inherits the daemon environment; it is not handed the `WICKED_*` run variables, which only the
  walkthrough recorder gets today); `governance/packs/README.md` lists the pack. Tests:
  `mcp_server_drop_in_is_governed_as_designed` (src/workflow.rs) and
  `mcp_server_pack_ingests_as_seven_guidance_rules` (crates/wicked-governance/tests). Engine
  version unchanged.

- **core#772 — a judge seat that answers with a provider refusal is a SEAT failure, not a
  REJECT; it is benched and the rotation moves on.** Dogfood run ab944664 (S17b): copilot's whole
  judge answer was `Error: You have exceeded your monthly quota`, exit 0. The rotation treated
  any `Ok` exit as "the seat answered", `parse_agent_verdict` failed the sentence closed to
  REJECT (`denialSource: agent_validator`, `condition: verdict_not_pass`), the seat was never
  benched (only `Failed` seats were reported), and the registry-order walk drew the same
  exhausted seat on every retry — two full build-gate rounds until the operator reassigned the
  creator. Now an `Ok` answer is first checked with the SAME recogniser the worker path benches on
  (`SeatFailureReason::classify_refusal`: quota / sign-in / forced-approval sentences; plus the
  wrapped runner's `(could not run …)` line and an EMPTY answer): a match is reported for the
  run's bench (`judge_refusals`, `source: "judge"`, the seat's own words) and the rotation goes to
  the next identity-distinct seat (evaluator ≠ creator kept; a seat that said anything of its own
  still ends the rotation — no verdict-shopping). When NO eligible seat remains the judge call
  returns the typed `JudgeUnavailable`; `AgentVerdict` gains `seat_failure: Option<String>`
  (in-process and bus-path wire, additive) and the fold books the denial under the new
  `UnitDenial.source = "judge_unavailable"` with a reason that names every seat failure —
  still a deny (fail-closed), never "agent validator rejected". The single-runner fallback gets
  the same check. A seat that wrote a PASS/REJECT word anywhere has answered (a REJECT about
  "unauthenticated requests" is never a sign-in refusal), an empty answer is benched under its own
  `empty_answer` token, only a SHORT answer (≤ 3 lines) can be a refusal and a sign-in refusal
  needs the CLI's own frame (`Not logged in`, `run /login`, an `Error`-led line), and a RETRY whose only distinct judges were benched by such failures is
  the same seat-failure denial — never a skipped (UNGATED) judge. Not in this change (actor.rs is IG1-core's): `denial_class` still folds the new
  source to `condition: verdict_not_pass`, so the escalation PROMPT still reads "verdict is NOT
  PASS" — the two match arms that give it its own class + prompt are listed on the PR.

- **core#766 — the verify floor re-runs a vitest head-only failure as its file alone before
  calling it a regression.** Dogfood run 049f77d8: a 5 s filesystem-walk `it` hit vitest's default
  timeout (`Test timed out in 5000ms`) under host load 45-80, the floor classed it a
  `regression` against a passing base and denied the test phase twice (~25 min each). The
  core#553 load-flake re-run existed but knew only `cargo test`: `isolated_rerun_argv` returned
  `None` for every other runner. A vitest id (`FAIL <file> > suite > name`) now re-runs as
  `<the check's vitest> run <file>` (`--config`/`--root` kept, `--changed`/`related`/the file
  list dropped; `--config`/`--root`/`--dir`/`--project`/`--workspace` kept so the file re-runs
  under the same project), witnessed by the file's ` ✓ <file> (N tests)` line with no skipped
  sub-count or the verbose line for exactly that id; two ids in one file share one re-run.
  Same gate as before: only on an oversubscribed host (1-min load above the CPU count), at most
  `MAX_FLAKE_RERUN` ids, a pass is `flaky_under_load` on the record, anything else stays a
  `regression`. `npm run test` (runner hidden behind a script), jest and go ids are not re-run.
- **core#742 — wicked-estate 0.16.7 → 0.21.0; `AnyStore` forwards the TS-S2A support plane.**
  Estate 0.21.0 added four required store-trait methods (`GraphRead::edge_supports`,
  `support_generation`, `support_owners`; `GraphWrite::replace_edge_supports` — ENGINE-CONTRACT
  §3.4) with no default body, and `crates/wicked-apps-core/src/store_any.rs` is the one
  out-of-tree implementor: the pin could not move until the four `on_backend!` arms existed.
  They do now (forwarded, never interpreted), the six manifests (root, apps-core, governance,
  council, core-ts) and both lockfiles name 0.21.0, a `lockstep` test asserts every manifest and
  lockfile names ONE estate release, and the AnyStore round-trip exercises the support plane
  through the generic bound and `&dyn GraphStore` on SQLite (and Postgres under the parity job).
  Unblocks core#692 (truncation cause on `review_scale`). core-ts ships a new `.node`; no wire
  change. Also lands estate 0.21.0's lineage/traverse/rules CLI for the gate hook (core#729).
- **core#515 — agent-socket dirs are masked in the validator jail on both OSes.** Since C8 was
  revised (#505) the Linux validator jail binds the host temp dir read-only, and `--ro-bind` does
  not block `connect()` on a unix-socket inode — `/tmp`-resident agent sockets (`ssh-*/agent.N`
  and friends) were connect-able from a validator script; the socket-dir masks existed but only
  the recorder's loopback jail applied them. Every network-restricting jail (the validator's
  `Deny` too) now masks `/run`, `/var/run`, the `.X11-unix`/`.ICE-unix`/`ssh-*`/`tmux-*` dirs
  under `/tmp` and the system temp dir, and `SSH_AUTH_SOCK`'s own directory when it lies strictly
  below a temp dir — bwrap with an empty `--tmpfs`, macOS with `(deny file-read* (subpath …))`
  beside its `(deny network*)`. Never the temp dir itself (C8) and never a dir holding a write
  root. The worker sandbox (network open) is unchanged — its agent access needs its own DES line.
- **core#744 — a creator that hits the turn ceiling opens a gate; the run is never "cancelled"
  by its own timeout.** Dogfood run ada5b0aa: the creator's rework attempt ran the repo's full
  journey suite under host load 90-220, hit the 2 h ceiling with 78 files of finished work
  uncommitted, and the engine emitted `runCancelled` — no gate, the worktree orphaned, "Retry" a
  brand-new run, and the skin showed the operator's own send-back note as the reason
  (studio#537). Now a `timed_out` capture takes the failure ladder's human decision point: the
  unit is Rejected under a `turn_timeout` denial whose text names the bound that fired in plain
  words (the daemon's `WICKED_UNIT_TIMEOUT_SECS` ceiling, or the plan step's `budget_secs` — which
  is LIFTED on the spot so an approve retries under the full ceiling), the partial transcript is
  kept, `stepFailed{failureKind: "timedOut"}` (new variant, additive) names the cause, and the run
  pauses at a `failure` gate: approve re-dispatches the unit as the next attempt on the same tree
  (an amendment rides it), the reassign surface moves it to another seat, reject stops the run
  and keeps the worktree. With no operator in the loop (`HumanConfirm::None`) the run FAILS
  (`sessionFailed`; the clean-only reap keeps a dirty tree) — `runCancelled` is reserved for a
  cancel somebody asked for; a one-seat team PA timeout (nobody to re-pick) follows the same rule
  (was: the cancel backstop). The fail-closed input-governance fold runs on the timed-out attempt
  too: a governed attempt with no hook record is denied `input_governance`, which dominates the
  `turn_timeout` denial on the unit and in the prompt. The two-seat PA seat-failover is unchanged.
  The three carriers
  now read the ceiling through one helper (`workflow::unit_timeout_ceiling`). Tests: operator
  gate (prompt names the env var, the kept tree, retry/reassign/stop; durable `failure` row; no
  `runCancelled`), budget lift ("1 min 30 s … lifted now"), no-operator → `sessionFailed`,
  approve → `Resumed` at attempt 1 with the amendment on the unit.
- **core#743 — a rework attempt's governance record reaches the wire.** Dogfood run ada5b0aa
  (crew 0.8.1 / core-ts 0.7.38): the creator's rework attempt — re-dispatched after a send-back
  on the cached ACP session — showed 0 `governanceHookFired` against 115 on attempt 0 and no
  `skillsSnapshotHanded`, while it edited 78 files. The hook HAD fired on every call (the gate is
  rebuilt per turn against `decisions_path_for(run, attempt)`); the record never reached the wire
  because (a) `governanceHookFired` is replayed from the decisions log at the FOLD, and an attempt
  captured `timed_out`/`cancelled` takes the terminal backstop before any fold, and (b) the
  handoff event was emitted once per ACP SPAWN, so a reused session reported nothing for its later
  turns. Fixed: `pipeline::disclose_hook_record` (the fold's decisions-log replay, factored: the
  brokered-MCP refusals for every unit, the hook's refusals and `governanceHookFired` for a governed
  one) runs at the backstop for every `timed_out`/`cancelled` attempt — the team PA's seat-failover
  timeout included — before the terminal frame or the re-dispatch; the ACP carrier emits
  `skillsSnapshotHanded` for every REUSED turn as well (same `gen`, the turn's own `ord`/`attempt`
  — one record per dispatch, the contract crew's live-generation pins already tolerate), emitted
  only once the turn is about to run on ACP (never for a reused turn rerouted to the wrapped
  carrier). Wire:
  no new types or fields; more `skillsSnapshotHanded` rows per ACP session. Tests: an actor fold
  of a governed `timed_out` attempt replays its `Edit` under attempt 1; two governed turns on one
  cached ACP session (attempt 0, then the `rework_of` attempt 1) each record the gate's `Write`
  answer in their own decisions log behind the ACP armed marker and each report the handoff.
- **core-ts 0.15.46** — 2026-11-19 — patch release on main e4c9616, carrying 16 PRs since 0.15.45: #1553, #1555, #1557,
  #1558, #1559, #1563, #1564, #1567, #1568, #1570, #1574, #1579, #1584, #1586, #1591 and #1595.
  - **A delivered pull request's red required check goes back to Build in a power run (#1591, crew#1623).** When the
    deliver script's trusted verdict is `checks_failed`, the deliver-refusal gate is answered by the same hand-off
    send-back as a review's NOT-PASS, carrying the failing job's findings (log redacted at capture), and it spends the
    same hand-off round budget. With the rounds spent, an unknown check state, or a phased run, the run stays parked at
    the gate for the operator. crew 0.18.18 waits for the PR's required checks before it calls a run done.
  - **A seat seen on the work's provider is no judge, for the monitor and creator exclusions too (#1595, core#1592).**
    The exclusion no longer counts a seat by name: a seat known to share the work's provider does not count, and the
    disclosed monitor re-admission then applies, so Codex judges work Pi and Claude share a provider for. A fix retry no
    longer parks at "no eligible judge seat remained".
  - **Judge coverage can be asked before a launch (#1558, crew#972).** `Core.judgeCoverage` answers whether the chosen
    seats cover an author plus an independent judge, by the gate's own rule. Additive; no run behaviour changes.
  - **A run's checks can be re-run on a rebased tree (#1559, crew#1493)** (`Core.checkRunTree`), so crew can re-deliver a
    conflicting pull request without pushing an unchecked tree.
  - **Git identity:** a seat's commits carry the operator's git identity whatever the seat configures (#1555, #1485); a
    name ending in a Unicode space keeps it (#1567, core#1565); a repository with no git identity says so on the run and
    at its gates, with the `git config` commands to run (#1568, core#1566).
  - **Project graphs for every seat kind:** a unit or project chat bound to a project graph reads it, read-only, for
    Claude, Codex and pi alike (#1563 and #1586; crew#1497, core#1571). Reading needs wicked-estate 0.35.7.
  - **Power runs:** a held checkpoint pause stays held across a daemon restart until someone answers it (#1584,
    core#1581); a change that spans several crates of one repository no longer pauses a run, only a second repository does
    (#1570, core#1572).
  - **Gates and redaction:** a tool call the engine refused before it ran no longer hides "Approve as your own
    judgment" at a failed-floor gate (#1564, core#1562); secrets in a refused command are redacted once, at capture
    (#1574, core#1569), and the redactor cuts URL userinfo, config-command secrets, continued lines and `--user=` forms,
    with every deny print redacted (#1579, core#1577).
  - **Release plumbing:** GitHub Releases for core-ts tags are drafted by CI after npm serves the packages, and the
    operator publishes them after certification (#1557, core#1552); #1553 pinned the published 0.15.45 platform lock entries.
  - **Known limits.** Quoted option names built to dodge the redactor are not cut, and an attached `-pVALUE` is not cut;
    the reconciled `awaiting_human` attempt stays unfenced (core#1585); the other limits named in the entries above
    stand. **Upgrade notes.** No `LaunchSpec` field change, gate protocol unchanged, no image rebuild; new binding methods
    `checkRunTree` and `judgeCoverage`.
- **core-ts 0.15.45** — 2026-11-17 — patch release on main 7a4a048, carrying 17 PRs since 0.15.44: #1487, #1490,
  #1510, #1511, #1512, #1514, #1515, #1516, #1518, #1519, #1521, #1526, #1527, #1530, #1539, #1547 and #1548.
  - **Judge independence is what the seat gateway observed (#1547, core#1543 P1).** A seat's identity for judging is the
    provider its launch was seen calling at the seat gateway. An approval from a judge seen calling the work's own
    provider is not independent: the one independent-judge search (used by both the judge rotation and the fallback
    ladder) moves on to the next seat, seats known to share the work's provider go last, and a denial always stands.
    The gate holds only when no independent seat is left. On the supported roster (Claude Code, Codex, Pi) Pi on its
    Anthropic route shares Claude's provider, so Codex judges Claude's work.
  - **Two seats complete a bug run, and a self-grade never passes (#1548, crew#972 decision 2).** With only two seats,
    the validator's author may judge when no other seat is left, but only from a fully observed launch on a provider
    outside the unit's history; acceptance test `two_seats_complete_a_bug_run_and_a_self_grade_never_passes`.
  - **One arbiter settles a rule dispute no three-seat council can sit for (#1526, crew#972).** Never a creator; the
    row says when the arbiter is the rule judge's own seat re-reading.
  - **Power-mode notes reach every turn; "no change" is a structured field; a steer stays with its step (#1521,
    core#1486, core#1495).** A worker that changes nothing says `NO-CHANGE: <why>`; a note repeated at a later retry
    still reaches every later turn, including a continuation re-armed after a restart.
  - **The engine publishes every answer an open gate takes (#1512).** New binding method `gateActions(runId)`; the
    list is the accepted set (each candidate runs through the decision path's own pre-checks), with one exception: an
    Apps publish consent is listed from the QE record's tree, so after the worktree changes since QE the list can offer
    an approve that answering refuses (core#1534). Studio's gate contract (studio#1178, for studio#1170) reads it.
  - **Reviews and judging:** a reviewer's FAIL is never a worker error or a failover (#1519); the rule judge reads a
    big change in up to eight parts (#1514; if any part remains unread, only BROKEN verdicts from the shown parts count
    and other results stay unchecked); the rule judge and a seat re-probe run under their own wall
    budget (#1511); a person's rule skip carries to later steps while the hunks are unchanged (#1516).
  - **Seats and floors:** seat egress is open by default, and an invalid `WICKED_SEAT_EGRESS_HOSTS` fails closed
    (#1487); a sign-in refusal is judged in the CLI's own frame and a sign-in bench is re-probed (#1510); a seat pod
    never ready by the deadline is `pod_not_ready` with its evidence and the arm is retried (#1527); the k8s write-back
    leaves eligible build-output directories and oversized untracked files out instead of failing the unit, while tracked
    changes and QE evidence that cannot fit still refuse the write-back (#1518); cancel kills the floor's checks and a
    host short of disk refuses the floor (#1530); the engine owns the QE evidence dir, and in power mode a fresh QE
    binding miss before any review re-runs QE, within the redo checks (#1515).
  - **Tests and lockfile:** #1539 (launch-bench comparison without the re-probe stamp); #1490 re-stamped the 0.15.44
    platform lock entries.
  - **Known limits.** core#1546 (W10 and below: a re-judge or floor re-run carries no work observation; payload
    redaction drops a record's endpoint; gateway log lifecycle; a 32-bit launch nonce; the bus judge path skips the
    provider check). A launch with no observation proves nothing: an ordinary judge's approval then stands under the
    existing identity rules (as before #1547), and only a validator author's re-admission (#1548) requires a fully
    observed launch, so it is refused. The bus judge path returns its verdict without the provider check. core#1549 (W6): the first judging after a
    repeat-page reset reads as unobserved and holds for a person. core#1531 (W10 x2, W8): arbiter identity edge cases on
    carried disputes and the seated count of a rejected arbiter ballot. core#1520 (W6, W4, W2): an undecodable running
    unit reads as between units for a steer; turn 1 still carries older amendment segments; nested amendment text.
    wicked-ci#76 (W6): the advisory selftest shows green over a U04 FAIL, so its green tick is not evidence. Observation
    covers the container floor only: the host floor has no gateway, so a host-floor judging is unobserved (and
    codex stays benched for repo-bound host runs unless `WICKED_CODEX_WORKTREE_OK=1`).
  - **Upgrade notes.** One new binding method, `gateActions(runId)`; no `LaunchSpec` field change; gate protocol 3 is
    unchanged. No Dockerfile change, so no image rebuild. With `WICKED_SEAT_EGRESS_HOSTS` unset seats now get open
    egress (an empty or `none` value keeps the no-route behaviour). A note that asks a seat to write
    "NO CHANGE NEEDED" no longer declares no change; ask for `NO-CHANGE: <why>`.
- **core-ts 0.15.44** — 2026-11-14 — patch release on main 4c1b431, carrying 2 PRs since 0.15.43: #1473 and #1480.
  - **Seats get the Rust toolchain (#1480, core#1476 slice A).** A builder or QE seat on a Rust repository has `cargo`:
    every seat image includes the checks floor recipe as a named stage, which links the pinned toolchain into
    `/usr/local/bin`. The checks floor no longer applies a repository `rust-toolchain` file (a `channel = "stable"` repo
    such as wicked-estate builds with the pinned toolchain instead of failing in a read-only `RUSTUP_HOME`). Each
    container seat unit's `CARGO_HOME` (and a full-posture unit's `CARGO_TARGET_DIR`) is per-run, per-CLI replica state,
    neither seeded from the host nor written back.
  - **Lockfile:** #1473 re-stamped the 0.15.43 platform lock entries.
  - **Upgrade notes.** No binding method change, no `LaunchSpec` field change, no new wire field; gate protocol 3 is
    unchanged. The checks floor and seat Dockerfiles changed, and their image tags hash the Dockerfile, so the engine
    builds new checks and seat images on first use after the upgrade (the first unit on each CLI takes longer;
    `wicked-core seat-image build <cli>` builds them ahead). Open egress for seats (core#1476 slice B, #1487) is not in
    this release.
- **core-ts 0.15.43** — 2026-11-12 — patch release on main c644735, carrying 3 PRs since 0.15.42: #1467, #1468 and
  #1471.
  - **A `cd` on its own line no longer fails the unit (#1471, core#1465).** `cd <dir>`, a line break, then a write is
    still refused (a failed `cd` would write in the previous directory), but the refusal is advisory when joining that
    line with `&&` would pass, and it names that remedy, so the seat retries instead of the unit being denied.
    `cd <dir> && cat > f <<'EOF'` with a plain-data heredoc now passes. The Bash write scan also judges a command after
    a line break or a glued operator (`&&`, `;`) as its own command. Also carries the Rust 1.100 clippy fix in
    `wicked-apps-core`.
  - **Corroboration counts estate-converted documents as docs (#1467).** `is_doc_path` lists the PDF, Word,
    PowerPoint, Excel, OpenDocument, RTF and EPUB extensions estate 0.35.4 indexes as Markdown, so a requirement named
    in such a file counts it as a doc mention, and those extensions are no longer taken for code when looking for
    unindexed source files. It has an effect only with wicked-estate 0.35.4 or later.
  - **Lockfile:** #1468 re-stamped the 0.15.42 platform lock entries.
  - **Upgrade notes.** No binding method change, no `LaunchSpec` field change; gate protocol 3 is unchanged. No new
    wire field; a leading-`cd` refusal can now be advisory. No Dockerfile change, so no image rebuild.
- **core-ts 0.15.42** — 2026-11-12 — patch release on main a574003, carrying 3 PRs since 0.15.41: #1460, #1462 and
  #1466.
  - **A Claude seat on the Kubernetes seat floor can read and edit its run's declared draft root (#1466, core#1461).**
    Every chat-made document, deck and page failed there, from two separate denies. The seat's `--settings` file was
    narrowed around the declared root only after the pod's copy of it was made, so the pod kept the state-home deny
    rules; it is now narrowed before the copy. The gate hook judged a `cd <draft root> && <write>` against a stale
    working directory left by an earlier call; a leading `cd` to one absolute path joined by `&&` now sets the write
    base, and only when nothing after it can run on a failed `cd` or move or re-read the working directory. Every
    other shape keeps every candidate base, as before.
  - **A Desk chat scoped to "All repos" runs on the Kubernetes seat floor again (#1462).** Every registered
    repository is a read root of such a chat, and the floor copied each one whole, with its ignored build output and
    the run worktrees under it, so the copy-in passed the 512 MiB stream limit and every turn on every seat was
    refused. A read-only plain root with its own `.git` is now copied as git lists it (tracked, plus untracked files
    that are not ignored); a `.git` gone since the plan is refused, never copied whole. A refused copy-in is reported
    as `copy_in_refused`, no longer as `root_unresolvable`.
  - **Lockfile:** #1460 re-stamped the 0.15.41 platform lock entries.
  - **Upgrade notes.** No binding method change, no `LaunchSpec` field change; gate protocol 3 is unchanged. Wire: one
    new seat-unarmed reason, `copy_in_refused`, in the seat-unarmed disclosure of a refused unit. No
    Dockerfile change, so no image rebuild.
- **core-ts 0.15.41** — 2026-11-12 — patch release on main 8b946a5, carrying 6 PRs since 0.15.40: #1448, #1450,
  #1451, #1452, #1454 and #1459.
  - **The requirements read carries a confidence-weighted headline, `coverage.weightedPct` (#1451, core#1445).**
    Optional on the wire and computed at the read; `real_pct`, `meets_minimum` and the coverage gate are unchanged.
  - **On Rancher Desktop's containerd engine, nerdctl builds and inspects images in the kubelet's `k8s.io` namespace
    (#1452, core#1449).** Floor and seat images built with nerdctl were invisible to the cluster's pods
    (`imagePullPolicy: Never`), so seats and the checks floor could not start. `~/.rd/bin/nerdctl` is now the last
    runtime candidate. docker and podman are unchanged.
  - **The Kubernetes checks floor copies each side with its own `.git` (#1454, core#1453).** A regression from the
    Docker floor: the pod copy had no `.git`, so repository tests that call git failed on head and base alike. HEAD
    names the side and `origin/<default>` names the run base; no other history is copied. Building it is best
    effort (a failure is logged and the tree is copied without it). Checks that name the base commit are no longer
    refused at prepare time.
  - **Kubernetes seat commits carry the operator's git identity again (#1459, core#1456).** A regression from the
    Docker runner: the pod was pointed at a host path for its global git config, so a delivered run's commits
    carried git's automatic identity (`seat@wicked.local`). The pod now gets only `user.name` and `user.email` from
    the seat-owned copy; signing, filters and other settings are not carried. An identity problem never refuses a
    unit.
  - **Committed host paths replaced with placeholders (#1450).** Evidence records, tests and fixtures only; no product
    source change.
  - **Lockfile:** #1448 re-stamped the 0.15.40 platform lock entries.
  - **Upgrade notes.** No binding method change, no `LaunchSpec` field change; gate protocol 3 is unchanged. Wire: one
    additive optional JSON key, `coverage.weightedPct` on the requirements read. The checks-floor Dockerfile
    (`containers/checks/node22-rust.Dockerfile`) changed: it trusts `/work/head` and `/work/base` in system git
    config, so its image tag changes and the floor image is rebuilt on first use. The seat Dockerfiles are
    unchanged. Rancher Desktop on containerd no longer needs the dockerd (moby) engine for the k8s runner.
- **core-ts 0.15.40** — 2026-11-12 — patch release on main 711f734, carrying 7 PRs since 0.15.39:
  #1400, #1410, #1417, #1420, #1421, #1442 (the Kubernetes runner, core#1383 B-1..B-6) and #1443.
  - **Seats, judges, sign-ins and the checks floor run as pods on a local Kubernetes cluster (#1400, #1410, #1417,
    #1420, #1421, core#1383).** `wicked-core cluster install --admin-context <ctx> --home <state home>` installs the
    pinned agent-sandbox controller (v1.0.10, sha-checked) and a scoped engine account once; install refuses a
    cluster without a pod pids limit or an enforced NetworkPolicy. `cluster status` is the diagnostics JSON and
    `cluster uninstall` removes the daemon's own objects and its credential. Each run gets a restricted namespace
    (default-deny egress, the model gateway only), seats get a replica of the tree copied in and a checked
    write-back, read-only units a throwaway view, and the checks floor runs its sides as offline pods. A run's
    namespace is deleted at every terminal transition, and the daemon's boot sweep deletes the namespaces of runs
    that are no longer live. New refusal kinds: `no_cluster`, `cluster_unreachable`, `controller_missing`,
    `admission_pending`, `image_unavailable`, `policy_refused`, `exec_stream_lost`, `pids_unlimited`.
  - **The Docker runner is deleted (#1442, B-6).** Seat containers, per-seat networks and their netns sidecar,
    gateway containers, Docker login containers and the image holders are gone; `seat-image hold` is gone. The
    container CLI (`docker`, `nerdctl` or `podman`) only builds and inspects images, into the store the cluster
    shares (`imagePullPolicy: Never`). `WICKED_SEAT_FLOOR=host` still selects the labelled interim host floor.
  - **Where a seat's arm spends its time (#1421).** New additive frame `seatArmTimed` (`session`, `ord`, `cli`,
    `ok`, `totalMs`, `phases[]` of `{name, ms, detail}`, `detail` a string or `null`), once per arm.
  - **Lockfile:** #1443 re-stamped the 0.15.39 platform lock entries.
  - **Upgrade notes.** A governed seat on the container floor now needs a local Kubernetes cluster (Rancher Desktop
    or Docker Desktop Kubernetes) and a one-time `wicked-core cluster install` into the daemon's state home; without
    one the unit is refused with a named kind, never run on the host. The checks floor is different:
    `WICKED_FLOOR_RUNNER=auto` (the default) tries pods on macOS only and falls back to the host floor, with the
    reason, when the pods cannot start (Linux `auto` runs on the host); only `WICKED_FLOOR_RUNNER=container`
    refuses instead. The engine's own
    credential lives at `<state home>/k8s` (0600), a new state-home subtree registered in
    `tests/fixtures/state-home-subtrees.json`; a consumer that mirrors that fixture (crew) needs the same entry.
    Wire: one additive event, `seatArmTimed`. No binding method change, no `LaunchSpec` field change; gate protocol
    3 is unchanged. The checks-floor and seat Dockerfiles are unchanged, so their image tags are unchanged; the netns
    image is no longer built.
- **core-ts 0.15.39** — 2026-11-11 — patch release on main a5dddf6, carrying 8 PRs since 0.15.38: #1411, #1416, #1425,
  #1426, #1427, #1428, #1431 and #1433.
  - **The requirements share counts only real behaviour (#1428, closes #1375 and #1235).** The share reads estate's
    `metadata.behaviour` on each definition: `stub` and `data` units leave the denominator as structural,
    `test_support` units (Rust `#[cfg(test)]` modules and `#[test]` functions in product files included) as not
    product; an absent, `real` or unknown value still counts. The test-directory rule also matches named kinds of
    test (`integration_tests/`, `unit-tests/`, `load_test/`), test-helper segments (`test_utils/`) and a `*_e2e/`
    directory whose code files are mostly tests by name; an arbitrary `*_tests/` or `*_e2e/` stays product. On the
    measured AutoGPT slice the share moves from 66% to 71%.
  - **Requirements carry a business domain (#1425, reqgraph Fix B).** `domain-graph` reads wicked-garden's
    `business_domain` annotation into an optional `requirement.business_domain` `{id, name, confidence}` and lists
    the areas in `metadata.business_domains[]` (purpose, requirement count, package directories); domain-model schema
    bundle 1.3.1. Keys, `SatisfiedBy` edges, overrides and coverage do not move. domain-graph no longer warns about
    its own kinds (#1376). The domain-extraction reviewer judges a page's business domains when the rules file
    carries them.
  - **POL-2101 records the stack check, accepts the reviewer's, and is N/A without code (#1426, closes #1381).** A
    code-writing unit is asked for one `STACK-CHECK: looked at … :: offers …` line; the record clause is kept when
    every code step's record or the reviewer's record states the check; the rule is NOT_APPLICABLE by fact on a
    change that touches only prose (markdown, reStructuredText, a license, readme or changelog) or images; a `.txt`
    or a lockfile still reaches the judges. A duplicated built-in still breaks it.
  - **A pack's rules enter a run's rule set only where its scope fits (#1427, #1414).** The mcp-server pack
    (MCPS-1001..1007) fits a run launched from the `mcp-server` preset or a change in a codebase that builds an MCP
    server; otherwise its rules are left out before the check and the note names them. An unknown fact removes
    nothing; an operator-edited pack rule is still judged.
  - **The boot reaper removes only worktrees its own daemon minted (#1431, #1373).** Each minted or adopted worktree
    carries its daemon's id in its git admin dir (`wicked-daemon`, a store digest, no path); an unknown-run tree is
    force-removed only when the marker is the reaper's own; an unmarked tree (another daemon's, or one minted before
    this release) is kept and reported.
  - **A Stop no longer holds the engine while its worktree is deleted (#1433, #1429).** A cancel's clean-only reap
    runs on its own thread; the cancel waits at most 500 ms for it, so a quick reap's `worktreeRetained` still comes
    before `runCancelled` and a slower one's comes after it, when the reap ends. A relaunch of the same run id waits
    its turn on the tree. `tests/load_actor.rs` (`WICKED_LOAD_GATES=1`) answers gates at N runs, Stops included, and
    asserts no actor command takes a second.
  - **A dispatch reads its worktree off the actor, once (#1411, #1390 part 2).**
  - **Lockfile:** #1416 re-stamped the 0.15.38 platform lock entries.
  - **Upgrade notes.** The behaviour half of #1428 needs a graph indexed by **wicked-estate 0.35.2 or later** (the
    estate that writes `metadata.behaviour`): install estate 0.35.2, then re-index the repository. A graph an older
    estate indexed carries no key, so its stubs and data classes still count and the share moves only by the
    test-directory rule. `requirement.business_domain` is filled only for a map made with **wicked-garden 12.67.0 or
    later** (the extractor that writes the annotation); otherwise it is absent. No binding method change, no
    `LaunchSpec` field change; gate protocol 3 is unchanged; no Dockerfile change, so the checks-floor and seat image
    tags are unchanged. Wire: the requirements graph gains the optional `business_domain` and
    `metadata.business_domains`. Event order (#1433): a cancel whose reap runs past 500 ms emits its `worktreeRetained`
    after `runCancelled`; a consumer must not assume `worktreeRetained` precedes the cancel.
- **core-ts 0.15.38** — 2026-11-11 — patch release on main a82ac4f, carrying 6 PRs since 0.15.37: #1399, #1403, #1404,
  #1405, #1407 and #1412.
  - **A targeted re-run with no targeted command is refused, never a test waiver (#1403, closes #1392).** A timed-out
    floor's report names what a `targeted` re-run would run (`targeted_test`, read before the first check runs); the
    gate refuses `targeted` when there is none and stays open with the alternatives named, and a targeted re-run that
    still finds no targeted command fails closed (`not_run`, denied). `accept_partial` remains the explicit waiver: its
    floor note leads with "tests waived by the operator (`accept_partial`)", and the gate and delivery receipts record
    `skipped[] {instrument: repo_checks, reason: waived_by_operator}`.
  - **The checks floor and seat images carry Python's test toolchain (#1404, closes #1401).** `python3-pytest`,
    `python3-yaml` and `python3-zstandard` from the Debian archive the images already use (plus `jq` in the checks
    image and `python3-venv` in the seat image): no PyPI, no new registry.
  - **The checks floor and seat images run Node 24, pinned 24.22.2 (#1412).** Up from 22: crew's SQLite uploads need
    Node 24.12 or later. The checks image, the seat image and the seat builder's default base pin the one release; a
    test holds it to crew's uploads requirement and every product repo's `engines.node`.
  - **The checks floor can build an allowlisted native addon (#1405, closes #1393).** `"native_rebuild":
    ["better-sqlite3"]` in `.wicked/checks.json` (allowlist `NATIVE_REBUILD_ALLOW`; any other name, a non-npm install
    or a missing package.json is a detection error) adds a `native-build` provisioning check after the scripts-off
    install: the floor npm's own node-gyp against the floor's node headers, offline, no npm lifecycle, onto a private
    tmpfs in the checks container; the shared read-only `node_modules` cache stays unbuilt. Never compared with the
    base, never reused from a journal.
  - **Run reads are served off the engine's actor, and every actor command is timed (#1407, #1390 part 1).**
    `sessions`, `sessions_detail` and `run_team` (crew's GET /runs, the stall watchdog's `listExecuting`, the run's
    team) are answered on the caller's thread from a read-only SQLite connection, one read transaction each, pinned
    between two actor commands when the actor gets there within 100 ms. Decisions stay on the actor; an in-memory or
    `postgres://` store, `WICKED_READ_MODEL=off`, a read error or a stopped actor keeps the read on the actor. The actor
    logs commands at or past `WICKED_ACTOR_SLOW_MS` (default 1000) and `actorStats()` (new napi method, synchronous,
    never queued) reports the running command, the backlog and p50/p99/max per variant. `tests/load_actor.rs`
    (`#[ignore]`) is the load harness.
  - **Lockfile:** #1399 re-stamped the 0.15.37 platform lock entries.
  - One binding method added (`actorStats()`, #1407); no `LaunchSpec` field change; gate protocol 3 is unchanged.
    Wire: `RepoChecksReport` gains the optional `targeted_test`. The checks-floor and seat Dockerfiles changed (#1404,
    #1412), so their content-hash image tags change and each image is rebuilt once on first use; the seat package pins
    are unchanged.
- **core-ts 0.15.37** — 2026-11-10 — patch release on main d79ea7d, carrying 4 PRs since 0.15.36: #1385, #1386, #1389
  and #1391.
  - **Docker running out of address pools is named, and the engine sweeps the networks it leaks (#1385, #1377,
    #1356).** A failed seat network create is classified: `address_pools_exhausted` (with list-and-remove advice),
    `container_runtime_down` only when the runtime is unreachable, otherwise `seat_network_unavailable` with the
    runtime's own error; both new kinds are an infrastructure `failure` gate (no bench, no failover, no runtime wait).
    The arming sweep runs at the first arm and then at most hourly, prunes unused seat networks after 1 hour, and
    removes a gateway's external bridge only when it is labelled, dangling, unattached, an hour old, its gateway
    directory is gone and its gateway container definitively does not exist. Networks the engine did not create are
    never touched.
  - **A skip's judge-only re-run no longer re-judges the process rules; a disputed rule no council can take says why
    (#1386, closes #1378 and #1379).** The step record names the reviewed attempt on a judge-only re-run, so the
    process rows come back from the cache. POL-2101's combined row records `recordUnsettled` and the hold reads
    `record_unsettled: …`; a council short of seats says who could sit and who the parties are (`seats_benched: …`)
    and records them in `council.eligible`. Who may sit, council size, the evidence bar and deny-dominates are
    unchanged.
  - **Seat networks take a /26 from a wicked-owned subnet pool (#1389, #1377 follow-up).** `WICKED_SEAT_SUBNET_POOL`
    (default `10.213.0.0/16`) cut into `WICKED_SEAT_SUBNET_PREFIX` slots (default `/26`, 24..=28): 1024 seat networks
    instead of Docker's ~31 default pools. A slot that overlaps a runtime network or a host route is skipped; the
    choice is made under a host-wide lock; a full pool is `address_pools_exhausted`. `WICKED_SEAT_SUBNET_POOL=runtime`
    keeps the runtime's own pools. A malformed pool or prefix, or a pool wider than a /12, is refused.
  - **Lockfile:** #1391 re-stamped the 0.15.36 platform lock entries.
  - No binding method, `LaunchSpec` field or gate-protocol change. The seat and floor Dockerfiles, the seat package
    pins and the base image are unchanged since 0.15.36, so the seat and floor image tags and gate protocol 3 are
    unchanged.
- **core-ts 0.15.36** — 2026-11-10 — patch release on main 12714c1, carrying 2 PRs since 0.15.35: #1371 and #1384.
  - **Every index is bounded by a budget sized from the code (#1384, wicked-crew#1481).** `max(120 s, files × 0.30 s) ×
    1.15`, files = what `git ls-files` lists for the tree, replaces the fixed 120 s on a launch's base re-index and the
    repo watcher's re-index, and bounds onboarding's first index (it had none). New binding method
    `indexBudget(tree)` → `{ trackedFiles, counted, budgetMs }`, which crew's project-graph refresh uses instead of its
    own fixed 600 s.
  - **Lockfile:** #1371 re-stamped the 0.15.35 platform lock entries.
  - One binding method is added (`indexBudget`); no `LaunchSpec` field or gate-protocol change. The seat and floor
    Dockerfiles, the seat package pins and the base image are unchanged since 0.15.35, so the seat and floor image tags
    and gate protocol 3 are unchanged.
- **core-ts 0.15.35** — 2026-11-09 — patch release on main 1e0344d, carrying #1368 and this release's own change.
  - **`indexRepoGraph(repoRef)` (new binding method) and a dirty-tree graph is not a run base (wicked-core#1230).** The
    checkout re-index crew 0.18.3's repo watcher calls, under the launch indexer's lock (`held` while a run on the repo
    is active); `graph_age` reads `dirty`; the state-home registry classifies crew's `repo-watch.json`.
  - **Lockfile:** #1368 re-stamped the 0.15.34 platform lock entries.
  - One binding method is added (`indexRepoGraph`); no `LaunchSpec` field or gate-protocol change. The seat and floor
    Dockerfiles, the seat package pins and the base image are unchanged since 0.15.34, so the seat and floor image tags
    and gate protocol 3 are unchanged.
- **core-ts 0.15.34** — 2026-11-08 — patch release on main ca1b591, carrying 2 PRs since 0.15.33: #1364 and #1365.
  - **A broken warning can be skipped with a reason (#1365, e2e-1105 CJ9).** A job with no issue that delivered its pull
    request held at the deliver step on a broken `warn` rule (`learn-linked-issue`), with no way on but stopping. A
    broken row of a `warn` or `info` rule now carries `waivable: true`, and the gate's skip takes it with a written
    reason, labelled on the run, the gate and the delivery. A broken `error` or `critical` rule is still reworked.
  - **Lockfile:** #1364 re-stamped the 0.15.33 platform lock entries.
  - No binding method, `confirmGate` argument or `LaunchSpec` field is added (`confirmGate`'s doc now says a waivable
    broken warning can be skipped). The seat and floor Dockerfiles, the seat package pins, the base image and the
    gate-hook protocol are unchanged since 0.15.33, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.33** — 2026-11-08 — patch release on main b798ec4, carrying 3 PRs since 0.15.32: #1359, #1360 and #1361.
  - **A Research job reads the web through the web source you picked (#1360, e2e-1105 CJ3/CJ12).** A claude unit used
    its own web tools instead: in the seat container WebFetch is refused, and WebSearch answers from the model
    provider, around the job's source. So the source got no call and the report had no fetched page. Every claude
    unit launch now denies those two tools, and the sourced report's gather
    and check (and the learn workflow's research step) say how to reach the web source's search and fetch.
  - **A Review a change reviewer's "reject" is its result, not a failed step (#1361, CJ13).** The `review-change`
    review closes with a recommendation (approve, approve with conditions, reject) and its verdict judges the review
    itself, so a well-founded reject no longer holds the run at an escalation before the semantic check and judge.
  - **Lockfile:** #1359 re-stamped the 0.15.32 platform lock entries.
  - No binding method, `confirmGate` argument or `LaunchSpec` field is added. The seat and floor Dockerfiles, the seat
    package pins, the base image and the gate-hook protocol are unchanged since 0.15.32, so the seat and floor image
    tags and gate protocol 3 are unchanged.
- **core-ts 0.15.32** — 2026-11-08 — release on main 02975a3, carrying 29 PRs since 0.15.31: #1303, #1304, #1307,
  #1308, #1309, #1311, #1312, #1315, #1317, #1321, #1323, #1324, #1325, #1327, #1328, #1330, #1331, #1332, #1333,
  #1341, #1347, #1348, #1349, #1350, #1351, #1352, #1353, #1354 and #1355. Most have their own entry earlier in this
  section; the highlights, and the entries the rest were missing:
  - **New kinds of work.** `sourced-report` (a read-only report whose every claim is re-checked at its source, CS3),
    `run-cost` (what a volume of jobs would cost, from crew's own run facts, CS6), and `interactive-draft-sourced`
    (#1353, CS5): Respond and Rework drafts from the person's own documents, built from interactive-draft's steps
    plus one fidelity-to-source check that holds at a human gate when it does not pass. interactive-draft is unchanged.
  - **Third-party run plugins (#1351, CS7).** A run plugin asks to observe run topics, not editor permissions; each
    topic is decided deny-dominates against the person's grants, and editor-plugin runs check run plugins with the
    run conformance cases r0-r5.
  - **Which skills a seat uses (#1352).** Every wrapped adapter records a `skillUsed` frame per attempt and skill:
    directed, opened, browsed (one command naming more than 3 skills) or ran.
  - **The person's context reaches every agent (#1325)**, Demo videos are recorded by the engine on the host (#1303),
    review and QE get the requirements a change touches (#1331), and a draft's page count is measured (#1333).
  - **The shipped guidance packs are judged, not recorded as N/A (#1317).** MCPS rules are judged on the change like
    any rule (a BROKEN denies); POL-2101 is judged on the change and on the records of the code-writing steps before
    the gate; the RVWL process rules are judged on the engine's record of the step and never block. A pack rule a
    person edited gets no overlay, and pack rows read the person's gate rulings like every rule.
  - **POL-2101 is N/A when no agent wrote code in the run (#1324),** read strictly from the run's record, with no judge.
    **With no agent creator, any eligible seat may judge (#1328),** and every such row says "no agent wrote this
    change: any seat may judge"; an author whose seat is unrecorded still refuses.
  - **qe-author-tests stays inside crew's contract (#1323):** its review instruction is back under 600 bytes and
    `QE-VERIFY-SUMMARY` puts `failed_on_base=` last.
  - **First run reads plainly (#1354).** The built-in mode rules open with a plain sentence ("Balanced runs ask before
    an MCP tool writes, until it is approved", "Ask-every-step runs ask before every MCP write", "Editor permissions
    beyond the defaults ask until you allow them"); seeds insert only absent rules, so existing stores keep theirs. Under
    crew, the boot line no longer says no wicked-garden is installed while crew is still seeding it.
  - **A slow container runtime is not a down one (#1355).** The runtime probe, the checks floor's version call and the
    seat network create each try up to 3 times, 500 ms apart, and fail only when every attempt failed; the runtime
    probe's bound per attempt is now 30 s (the other two keep their own). A loaded host no longer gets
    `container_runtime_down`.
  - **Binding:** adds `Core.supportsRunContext()` and `setRunContext(runId, contextJson)`; `matchRules` is unchanged
    (moved in the file). **Seat images:** `seat.Dockerfile` now installs wicked-ledger 0.6.1 (#1307), so every seat
    image tag changes and is rebuilt on first use; the floor image tag is unchanged.
  - **Lockfile:** #1304 re-stamped the 0.15.31 platform lock entries.
- **core-ts 0.15.31** — 2026-11-06 — patch release on main 0935c45, carrying 5 PRs since 0.15.30: #1294, #1298, #1299, #1300 and #1301.
  - **A rule's machine check no longer refuses work the rule is not about (#1299, F11).** A machine obligation decides
    its rule alone only where a step scope the rule's author wrote selects it; anywhere else a distinct judge first
    rules whether the change is the work the rule speaks of. Studio's "Tests with every fix" starter no longer
    refuses every new app by chat, and an untested bug fix still denies.
  - **A brokered MCP call on a hook-free seat is not a suppressed hook (#1300, F16).** The MCP broker's own claim in a
    unit's decisions log counts toward the hook-fired check (core#34) only when the phase's marker names a carrier
    that runs a hook, so a chat turn on a container (`os_sandbox`) or ACP seat that calls a registered MCP tool
    completes instead of being denied "hook-fired sentinel missing". Any other claim without a sentinel still denies.
  - **A deliver rule check that cannot run names each deferred rule (#1298, e2e-1105 F4c).** With no pull request
    text, or no readable rules, every rule deferred to delivery gets an `unchecked` row with an evidence key, so the
    person can skip it with a reason or re-check it instead of looping on "Re-check the rules".
  - **A drafted document can be restyled (#1301, F8).** The `interactive-draft` preset tells the drafter to write every
    colour and font as a theme token with a fallback (`var(--wi-bg, #…)`, …) and never to declare `--wi-*` itself, so
    the theme wicked-interactive supplies re-colours every slide or page.
  - **Lockfile:** #1294 re-stamped the 0.15.30 platform lock entries.
  - No binding method, `confirmGate` argument or `LaunchSpec` field is added. The seat and floor Dockerfiles, the seat
    package pins, the base image and the gate-hook protocol are unchanged since 0.15.30, so the seat and floor image
    tags and gate protocol 3 are unchanged.
- **core-ts 0.15.30** — 2026-11-06 — patch release on main 773687f, carrying 2 PRs since 0.15.29: #1287 and #1291.
  - **A disputed steering rule goes to a bounded rule council (#1287, DES-RULE-CHECK-001 rev 2, Part A).** When the
    engine's rule judge and the review seat disagree on one rule at a review or QE gate, a three-seat council of
    seats distinct from every party rules on it. Anything short of a ruling is the new rule status `disputed`, which
    holds like `unchecked` and takes `retry_rules` / `skip_rules`. Rule receipt rows gain `origin`, `judgeIds`,
    `evidenceComplete`, `reviewer` and `council`, so a skin that lists rule statuses should expect `disputed` and the
    new fields.
  - **Lockfile:** #1291 re-stamped the 0.15.29 platform lock entries.
  - **Binding docs:** `confirmGate`'s doc comment (`index.d.ts` and `lib.rs`) now says that `retry_rules` and
    `skip_rules` apply wherever a rule layer is in the unit's denial record, `review_adjudication` included, and
    that `skip_rules` takes unchecked or disputed rules but never a broken one; it said `rules_unchecked` gates only.
  - No binding method, `confirmGate` argument or `LaunchSpec` field is added. The seat and floor Dockerfiles, the seat
    package pins, the base image and the gate-hook protocol are unchanged since 0.15.29, so the seat and floor image
    tags and gate protocol 3 are unchanged.
- **core-ts 0.15.29** — 2026-11-05 — patch release on main eaea6a2, carrying 2 PRs since 0.15.28: #1283 and #1284.
  - **The catalog by verb (#1284, DES-CATALOG-002 Lane A).** Gate rubrics as data (`parity`, `cited-findings`,
    `fidelity-to-source`) and 16 new presets ship in the bundled engine. A plan-gate answer may name the gate it
    expects: `confirmGate(…, expectOrd, expectPlanRev)` (trailing and optional), compared inside the engine, which
    refuses a mismatch with an error that starts `gate_changed:`. A SEND-BACK at `plan_approval`
    (`confirmGate(run, false, note, "request_changes", …, planRev)`) has the lead re-plan with the note and holds the
    next revision for approval. The new static `Core.supportsPlanSendBack()` returns `true`; napi drops undeclared
    trailing arguments, so a skin checks it before sending either. crew's catalog v2 wire (Lane C) pins this release.
  - **Lockfile:** #1283 re-stamped the 0.15.28 platform lock entries.
  - The only binding changes are the two trailing `confirmGate` arguments and `supportsPlanSendBack`; no `LaunchSpec`
    field is added. The seat and floor Dockerfiles, the seat package pins, the base image and the gate-hook protocol
    are unchanged since 0.15.28, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.28** — 2026-11-05 — patch release on main 31694e3, carrying 2 PRs since 0.15.27: #1280 and #1281.
  - **A rule whose subject is the delivery is checked at the deliver step (#1281, SWAP 6).** A rule carrying
    `obligations: ["evidence:delivery"]` is `deferred` at review and QE instead of holding the gate; the deliver step
    judges exactly those deferred rules against the pull request text the deliver command writes to
    `WICKED_DELIVER_TEXT_OUT`, on a seat distinct from the creators (broken denies, unchecked holds). crew's deliver
    script writes that file, so crew 0.17.0 pins this release.
  - **Lockfile:** #1280 re-stamped the 0.15.27 platform lock entries.
  - No binding method or `LaunchSpec` field is added. The seat and floor Dockerfiles, the seat package pins, the base
    image and the gate-hook protocol are unchanged since 0.15.27, so the seat and floor image tags and gate protocol 3
    are unchanged.
- **core-ts 0.15.27** — 2026-11-05 — patch release on main 59f33f5, carrying 2 PRs since 0.15.26: #1276 and #1277.
  - **Every steering rule in force is checked at review (#1277, DES-RULE-CHECK-001 S2 + S3).** A review unit's gate
    reads the project's in-force rules from the policy store, matches them against the job, and has a judge distinct
    from the creators rule on each one with evidence; a rule can carry a machine check that decides it. A rule that
    neither its machine check nor a judge decided holds the gate (`rules_unchecked`): `confirmGate` answers it with `retry_rules` or `skip_rules` (each skipped rule with
    its reason). A rule the person's own instruction conflicts with is WAIVED, and the person confirms it.
    `matchRules` gains `job.repo` and `job.paths`. crew's rules route (crew#1370) needs this release.
  - **Lockfile:** #1276 re-stamped the 0.15.26 platform lock entries.
  - No binding method or `LaunchSpec` field is added (`confirmGate` takes two new answers; `matchRules` reads two new
    job fields). The seat and floor Dockerfiles, the seat package pins, the base image and the gate-hook protocol are
    unchanged since 0.15.26, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.26** — 2026-11-05 — patch release on main 51813f3, carrying 2 PRs since 0.15.25: #1272 and #1274.
  - **`matchRules` (#1274, DES-RULE-CHECK-001 S1).** `Core.matchRules(argsJson)` (static, pure: no store, no model)
    answers which in-force rules a job is checked against: one match per rule, none dropped, each `applies`,
    `may_apply` or `not_applicable` with the facts that decided it. crew's launch brief lists every rule through it, so
    a crew that relies on it needs this release.
  - **Lockfile:** #1272 re-stamped the 0.15.25 platform lock entries.
  - One binding method is added (`matchRules`); no `LaunchSpec` field. The seat and floor Dockerfiles, the seat package
    pins, the base image and the gate-hook protocol are unchanged since 0.15.25, so the seat and floor image tags and
    gate protocol 3 are unchanged.
- **core-ts 0.15.25** — 2026-11-04 — patch release on main 5b930e5, carrying 5 PRs since 0.15.24: #1266, #1267,
  #1268, #1269 and #1270.
  - **`judgeMcpCall` (#1267, crew#1337).** `Core.judgeMcpCall(requestJson)` (static, like `evaluateMcpCall`) judges
    one brokered MCP call for a unit WITH its arguments, so an argument-triggered rule fires, and records nothing.
    crew's data gate judges a live source's call with it; crew falls back to the unit's tool list on an older addon.
  - **A plan approval carries the operator's note (#1270, crew#1139).** At a `plan_approval` gate, `confirmGate`'s
    `amend` (with or without an edited plan) lands on the first creator step the plan releases, as
    `unitReworkAmended`; `HumanDecision::EditPlan` gains `note`. `Core.supportsPlanGateNote()` says the addon carries
    it.
  - **Dependencies:** #1268 moved rustls to 0.23.46 in both lockfiles. #1266 re-stamped the 0.15.24 platform lock
    entries. #1269 is docs only.
  - Two binding methods are added (`judgeMcpCall`, `supportsPlanGateNote`); no `LaunchSpec` field. The seat and floor
    Dockerfiles, the seat package pins, the base image and the gate-hook protocol are unchanged since 0.15.24, so the
    seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.24** — 2026-11-04 — patch release on main 13ec79b, carrying #1263 since 0.15.23.
  - **`firstUseOnly` on an MCP ask (#1263, crew#1333).** The engine reads the policies' claim before the first-use
    override and marks an ask `first_use_only` when the claim alone would let the call run (no deny, no
    `mcp:approval` obligation). The call verdict, the unit's tool list entry (`listMcpTools`) and the preview cell
    (`previewMcpCalls`) carry it as `firstUseOnly`, on the wire only when true; rule ids and the receipt are
    unchanged. crew's data gate admits exactly that ask for a live source, so a crew that relies on it needs this
    release.
  - **Lockfile:** the 0.15.23 platform entries were not re-stamped (the workflow's re-stamp PR #1264 was closed as
    superseded by this cut); the five entries stay version-less stubs, which this release's re-stamp fills.
  - The seat and floor Dockerfiles, the seat package pins, the base image and the gate-hook protocol are unchanged
    since 0.15.23, so the seat and floor image tags and gate protocol 3 are unchanged. No binding method or
    `LaunchSpec` field is added.
- **core-ts 0.15.23** — 2026-11-04 — patch release on main 4ba99b7, carrying 3 PRs since 0.15.22: #1258, #1260 and #1261.
  - **`answer_only` (#1260, crew#1311).** A def's last, non-code phase (and a plan step) may declare `answer_only`;
    the substance floor then accepts a short answer from that unit and still rejects an empty or whitespace-only one.
    `WorkflowDef::validate` refuses it on a code phase and on any phase but the last (`AnswerOnlyMisplaced`,
    `invalid_def` for a plan). crew's one-shot seat turn (the standing-order parse, and "Ask a question of this
    data") sends it, and `PlanStep` refuses unknown keys, so a crew that sends it needs this release.
  - **D-7 narrows (#1261, DES-KNOWLEDGE-DATA-001 §9.3).** An Apps unit (`apps-turn`, `apps-publish`) is refused a
    brokered tool only when the tool's class is `write` or `destructive`; a `read` goes on to the gates every unit
    passes, and crew's data gate decides rows and visibility. The rule id `engine:apps-no-source-tool` is kept. The
    apps-turn and apps-publish prompts say "never call a write tool or an action".
  - **Lockfile:** #1258 re-stamped the 0.15.22 platform lock entries.
  - The seat and floor Dockerfiles, the seat package pins, the base image and the gate-hook protocol are unchanged
    since 0.15.22, so the seat and floor image tags and gate protocol 3 are unchanged. No binding method or
    `LaunchSpec` field is added.
- **core-ts 0.15.22** — 2026-11-03 — patch release on main 01e91b1, carrying 2 PRs since 0.15.21: #1251 and #1254.
  - **Apps presets (#1251, DES-APPS-001 K0).** Two built-in presets with fixed plans that skip the plan gate:
    `apps-turn` (build, then crew's `wicked-crew apps-check`, then a review on a distinct seat) and `apps-publish`
    (`wicked-crew apps-check --publish`, then the run's QE unit, then `wicked-crew apps-produce` behind a consent
    gate). An Apps run's contract carries `assurance.apps: {preset}`. Launch admission requires the governed container
    floor, a broker URL, the app's registered repository and two usable seats, and refuses reduced assurance, power
    mode, a deliver step and a user plan. A publish's QE is forced with the new `basis: 'preset'` (clients that switch
    on `basis` see a new value): it is never re-scored or skipped, the launch's `exclude_seats` keep the turns'
    builders off it, and produce waits for a bound QE PASS from a distinct reviewer on the tree the run holds. Every
    unit of an Apps run is denied every registry tool (`engine:apps-no-source-tool`), and the repo-checks floor runs
    nothing from an app repository. No binding method or `LaunchSpec` field is added.
  - **Lockfile:** #1254 re-stamped the 0.15.21 platform lock entries.
  - The seat and floor Dockerfiles, the seat package pins, the base image and the gate-hook protocol are unchanged
    since 0.15.21, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.21** — 2026-11-03 — patch release on main ca90345, carrying 5 PRs since 0.15.20: #1243, #1245, #1246,
  #1247 and #1248.
  - **Built-in workflows (#1243, #1248).** Four new presets fill the catalog's gaps: `docs` and `test-plan` (each
    writes in a `build` step, so the run delivers its pull request and the evidence floor applies, then an
    independent check), and the read-only reports `validate-docs` and `test-analysis`. None requires QE acceptance.
  - **Seats (#1247).** A review unit can read the work it reviews: a run's declared write roots are read roots of
    every unit, a seat container's Claude fence opens around the run's declared roots it mounts, and a codex review
    is given its paths as the seat mounts them. The live output stream no longer elides a flush over 2 KB: it is
    split into deltas of at most 2 KB, and only a single flush past 16 KB is still head+tail elided first. The
    first-party Document editor may load web images and fonts (new insert-only rule `EDITOR-BUILTIN-DOC-MEDIA`).
  - **Lockfile and docs:** #1245 re-stamped the 0.15.20 platform lock entries; #1246 rewrote the README's opening.
  - The seat and floor Dockerfiles, the seat package pins, the base image and the gate-hook protocol are unchanged
    since 0.15.20, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.20** — 2026-11-01 — release on main 5637b20, carrying 36 PRs since 0.15.19: #1183, #1184, #1189, #1190,
  #1192, #1193, #1195, #1196, #1197, #1199, #1200, #1201, #1202, #1203, #1204, #1205, #1207, #1211, #1212, #1214, #1215,
  #1218, #1219, #1220, #1221, #1222, #1223, #1224, #1225, #1226, #1229, #1231, #1234, #1237, #1238 and #1240.
  - **Requirements (#1215, #1223, #1226, #1234, #1237, #1238, #1240).** The requirements graph lives in estate and is read
    from there. A run keeps mapping until the configurable minimum coverage (default 80%), and the minimum counts real
    requirements only: placeholders, tests, data files and TypeScript shapes are not behaviours. The read says which
    graph build it lists, and gives the engine's verdict on each listed row (#1240): `rows` carries `real` and
    `uncounted` (`structural`, `not_product` or `unindexed` for a row the share does not count). Domain extraction
    brackets the seat's extract with host steps (#1221) and reviews the page it mapped (#1222).
  - **Floor (#1184, #1190, #1192, #1197, #1199, #1200, #1203, #1204, #1220).** The repo-checks floor can run in a fresh
    Linux container: with `WICKED_FLOOR_RUNNER=auto` (the default) only a macOS host whose container runtime answers
    uses it, falling back to the host sandbox with the reason; Linux hosts keep the host floor (`bwrap`) unless the
    switch is set, and `sandbox` keeps the host floor. A cargo workspace's affected test set is computed at the creator floor. Retries and the base
    compare cover only a failed check's failing tests, an override carries to a later floor on the same tree, and the
    floor, QE reviewer, team and judge stop waiting on each other (#1224).
  - **Power mode and activity (#1195, #1207, #1211, #1212, #1218, #1231).** Live tool activity from codex and pi
    streams, with a heartbeat for quiet seats. The orchestrator hears the person's personality and proposes a memory
    for what it witnessed. QE gets the floor's evidence. There is a live token meter for a working step.
  - **Seats (#1219, #1225, #1229).** Every bound agent unit carries the pinned git dir its seat container needs. Seat
    images are held against a runtime's image GC and a missing base is rebuilt. A long prompt reaches a seat container
    in a file, never as one argv element.
  - **Asks (#1214):** a seat's ask can let the operator pick several choices.
  - **Fixes and tests:** #1183, #1189, #1193, #1196, #1201, #1202, #1205.
  - A new checks image (`containers/checks/node22-rust.Dockerfile`, #1220). The seat and floor Dockerfiles, the seat
    package pins, the base image and the gate-hook protocol are unchanged since 0.15.19, so the seat and floor image tags
    and gate protocol 3 are unchanged.
- **core-ts 0.15.19** — 2026-10-29 — patch release on main 0ce5c39, carrying #1179, #1180 (core#1113) and #1181.
  - **Power mode: time against the estimate is the orchestrator's own turns (#1179).** Floors, reviewers and waits on
    a person no longer count towards the struggle signal.
  - **The automatic creator-floor retry is skipped when no failure is head-only (#1180, core#1113).**
  - **Power mode: a spread pause needs a spread past the intake's planned scope (#1181).** Answering it moves the
    baseline to the accepted spread.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.18, so the seat and
    floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.18** — 2026-10-29 — minor feature release, carrying #1174 (power mode), #1175 (core#1173) and #1176 (core#1172).
  - **Power mode (#1174, program DES-POWER-MODE):** `LaunchOptions.power` and `Core.supportsPowerMode`; the intake QE plan
    on the PA scope step (`RIGOR` line, rigor record on `AgentSession.power`); the `build` step as one multi-turn
    orchestrator session with checkpoints at turn ends, commits and a 15 min timer; rigor history rows
    (`rigorRescored`), raises held for the plan's next boundary, evidence-based lowering only before hand-off; the
    checkpoint pause and `answerPowerPause`; hand-off NOT-PASS sent back to the same session up to 3 rounds;
    `setPowerMode`, `raiseRigor`; the full suite at the verify floor from high rigor; operator messages queued for
    headless runs (a broadcast inject was dropped before); the opt-in `wicked.run.*` bus mirror
    (`WICKED_RUN_MIRROR=1`); `powerActivity`, `powerTurnStarted/Completed`, `powerCheckpointReached`,
    `powerHandoffStepped`, `powerToggled`, `powerIntakePlanned` frames.
  - **The deliver lift regenerates a declared generated file beside a changelog conflict (#1175, core#1173).**
  - **A failure the check's own retry cleared is reported as flaky, not the change's (#1176, core#1172).**
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.17, so the seat and
    floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.17** — 2026-10-29 — patch release on main da3143e, carrying #1169 and #1170.
  - **The verify floor stands on a fix-floor override on the same tree (#1170, core#1168, J4):** a verify floor whose failing checks were all reused from the creator floor result the operator overrode (same unit and attempt, same tree and base, the reuse not set aside, no failing name that also ran fresh, no timeout) carries that override instead of escalating again, labelled "override carried from fix (unit N), same tree" on the gate's receipt, the run's contract and the delivery (`floorOverride.carriedFrom` names the original result; additive), and keyed as the verify result so the deliver phase stands on it.
  - **The deliver refusal gate says why a changed tree needs a new override (#1169, core#1114).**
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.16, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.16** — 2026-10-28 — patch release on main 3cd865a, carrying #1163, #1164 and #1165.
  - **A release cut no longer strands in-flight runs that added a changelog entry (#1163, core#1161, J4 brick):** when every conflicted path is a changelog (`CHANGELOG.md` / `CHANGES.md`, any case, any depth), the deliver lift keeps main's copy and places the run's new `[Unreleased]` entries (compared whole, bullet plus continuation) under main's current `## [Unreleased]`, in their subsection; the lifted tree is re-verified and delivered. Any other conflict, a run edit outside `[Unreleased]`, a rewritten entry, or no `[Unreleased]` in main still strands with the recoverable `LIFT-CONFLICT` card.
  - **On a re-used QE run, the latest attempt's reviewer verdict is the one delivery reads (#1164, core#1162, J4 brick):** when the isolated reviewer's reply ends on a ledger verdict it did not record (or its own record is outranked by an earlier attempt's), the engine records it under the reviewer's nonce (`recorded_by: wicked-core`), dated after every verdict on the QE run, with the ledger's `index-drift.json` written first; a failed bind names the newest verdict's writer.
  - **A step whose only other seat monitored it still gets a judge (#1165, crew#972):** monitors are excluded only while a distinct judge remains; otherwise a monitor judges, labelled `team-monitor fallback`.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.15, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.15** — 2026-10-28 — patch release on main 062b5db, carrying #1154, #1156, #1158 and #1159.
  - **A JS run's seats find the worktree's dependencies installed, for their platform (#1158, core#1155, J4 brick):** before an attempt's seats run, the engine runs `npm ci --ignore-scripts` in the run's worktree under the floor's sandbox, with `--os=linux --cpu=<arch> --libc=glibc` for container seats, records the platform and lockfile digest in `node_modules/.wicked-seat-deps.json`, and tells the seats not to reinstall; a live-worktree floor treats another platform's install as a gap.
  - **A failed floor's gate keeps the operator's judgment when QE has no bound verdict (#1159, core#1153):** an unbound QE record is tolerated behind a failed floor like INCONCLUSIVE (QE acceptance stays required at delivery); a no-change floor fix keeps the QE record; a stale record keeps its verdict; the prompt says why the judgment is withheld when a FAIL stands.
  - **Verify reuses the fix floor's checks in any order (#1156, core#1152):** guarded by a tree re-hash after fresh checks and a full no-reuse re-run when a fresh check fails after reused ones; `repoChecksEvaluated` carries `reusedFrom` (core-ts constructors and `index.d.ts` updated).
  - **A seat that says it is out of extra usage is benched for quota (#1154, core#1069 classifier half).**
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.14, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.14** — 2026-10-27 — patch release on main 0bfee04, carrying #1141, #1145, #1146 and #1147.
  - **Verify reuses the fix floor's checks on the same tree and base (#1145, core#1144, J4):** the creator (fix) floor runs on a clean checkout of the seat's tree and records the checks it ran itself; the verify floor on the same tree, base, posture and check identity reuses them suffix-only (never `install`, a timeout, the guide's `affected` subset or a check that could not run) and says so on the gate's floor note and in `RepoChecksReport.reusedFrom`. Each creator floor now builds on a fresh checkout, so a JS repo runs its `install` there.
  - **An honest "no change" answer to a red floor is accepted (#1146, core#1142, J4):** `NO CHANGE NEEDED` is read anywhere in a line, in any case, unless negated, conditional or quoted; a worded no-edit reply after the unit's own failed floor is a no-change answer and opens the floor's escalation without a re-run; an all-base-red floor takes no automatic round.
  - **The judge pool never says a reviewer built the work (#1147, core#1143):** the excluded own seat's reason follows its role (built this work, wrote this review, ran this step).
  - **The queued-seat timing test is stable under CI runner load (#1141, core#1126).**
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.13, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.13** — 2026-10-27 — patch release on main bca3cbd, carrying #1135, #1136 and #1140.
  - **A review is no longer refused as a self-review of work its seat never built (#1135, J6):** a guarded read step authors nothing; a worker failure that left the tree unchanged takes its seat back out of the authors (`WorkUnit.author_probe`); a kept guarded edit still authors.
  - **A print-only `sed` after `cd` into a read root is a read, not a boundary write (#1135, J6):** every other `sed` shape fails closed.
  - **New built-in workflow `analyze` (#1136, crew#1157):** one read-only `understand` step, `answer`, on the `wicked-garden-search` skill that cites file:line beside every symbol or graph path and names an unbound repository as not indexed; it can never write and has no creator, deliver or QE acceptance. crew runs analysis chats on it.
  - **The floor cache keeps a free-disk floor on its volume (#1140, core#1138):** the cap pass before every floor holds the cache to the smaller of the total cap and what keeps the larger of 15% of its volume and 20 GB free (`WICKED_REPO_CHECKS_FREE_FLOOR_PCT`, `WICKED_REPO_CHECKS_FREE_FLOOR_GB`; both `0` turns it off), taking least recently used leaves no floor holds; `Core.floorCacheUsage()` gains `freeDisk`.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.12, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.12** — 2026-10-27 — patch release on main 9fee2f1, carrying #1117, #1127, #1128, #1129, #1130, #1132 and #1133.
  - **A Finder-opened state home no longer refuses every worker launch (#1117, J1/J4):** OS metadata (`.DS_Store`, `._*`, `.Spotlight-V100`, `.Trashes`, `.fseventsd`, `Thumbs.db`, `desktop.ini`, `Icon\r`) is ignored by the unregistered check at every level and stays outside the worker Read fence; any other unknown entry still refuses launches.
  - **The floor's copies of a repo behave like a real checkout (#1127, J4/J5):** the base, verify and deliver copies honour the repo's eol attributes, and the base copy has its own git context.
  - **The core suite passes inside the repo-checks floor's sandbox (#1128).**
  - **A container runtime blip is an infrastructure fault, never a seat failure (#1129, J4):** a failed container unit is read against a fresh runtime probe; while the runtime is down the runner waits inside a bounded window (`WICKED_RUNTIME_WAIT_SECS`, default 180 s) and re-runs the unit on the same seat, else pauses at a failure gate that names the runtime. Wire (additive): new `containerRuntimeWait {session, ord, attempt, cli, phase, waitedSecs, windowSecs}`.
  - **A CHANGELOG-only lift conflict no longer fails the delivery (#1130, J4):** the engine lift union-merges it.
  - **A daemon restart resumes the interrupted floor and never re-plans the run (#1132, J4).**
  - **Gates no longer strand good runs (#1133, J4):** an inconclusive QE result is `inconclusive`, not a FAIL; the operator can skip QE acceptance at a gate with a reason (`confirmGate` action `skip_qe`, reason in `amend`), labelled like a launch skip; a refused boundary write beside a failed floor is reported beside it; the floor names the head-only failures.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.11, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.11** — 2026-10-26 — patch release on main 9d2778f, carrying #1124 (core#1122).
  - **The repo-checks floor cache is capped as a whole and dropped at a run's end (#1124, core#1122):** the cap pass before every floor also enforces a total cap over every repository (`WICKED_REPO_CHECKS_TOTAL_CAP_GB`, default 40), taking the least recently used run leaves first and never a leaf a floor holds; it removes a leaf no floor has used for 7 days; a terminal run's floor cache is dropped by its workdir, including runs with no registered repository. New static `Core.floorCacheUsage()` (JSON: path, bytes, caps, idle TTL, per-repository sizes, floor log store) for crew's diagnostics.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.10, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.10** — 2026-10-25 — patch release on main 3b5571f, carrying #1118, #1119 and #1120.
  - **A quota bench expires: the seat is re-probed and comes back (#1118, PRODUCT-WORKS J4):** a quota-class bench (`quota_exhausted`) now carries `benched_until`: the provider's stated reset time (bounded to one minute .. seven days), else a backoff of 15, then 30, then 60 minutes. Once due, the seat must answer one cheap READY call (the judge's ungoverned one-shot carrier) before it is seated again; a seat that does not answer is re-benched with the next backoff. A quota bench persisted before this change is due at once. Sign-in, missing-binary and host-policy benches keep their meaning. Wire (additive): `seatBenched` gains `benchedUntilMs` (`null` for a bench that never lifts by itself) and `source: "reprobe"`; the new `seatBenchLifted {session, ord, cli, reason}` says a seat is back; `UnitEvidence.bench_reprobes` and `JudgeRefusal.reset_at` are absent when empty.
  - **`floor probe` writes the guide back as it was written (#1119):** fields left out by the author (`failedExit: []`, `stage: []`, `invalidatedBy: []`, `probes: {}`, a blocks-only parser's `failed: []`) are skipped when empty, so the written-back guide re-parses to the same guide and stays schema-valid.
  - **The seed build guide is re-probed on main (#1120):** `.wicked/build-guide.json` only (version probe + `runnerVersion`); no engine change.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.9, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.9** — 2026-10-25 — patch release on main e962c77, carrying #1115.
  - **Deliver honors the operator's floor override on the same tree, base and checks (#1115):** the ordinary guarded floor records its exact identity (`RepoChecksReport.key`: tree, base, and a digest of the stage, package dir and check set), the operator's override carries that key (`floorOverride.key`), and the deliver lift stands on the override without re-running the checks only when the tree it ships, its base, the check set it detects and the live worktree are all unchanged. It says so on the unit's output and never records the tree as verified; anything different re-verifies as before. A failed deliver re-verify now offers "Approve as your own judgment" for exactly that result at the refusal gate; it is recorded keyed and the deliver phase re-runs. QE acceptance stays required.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.8, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.8** — 2026-10-25 — patch release on main e88ea6a, carrying #1065 and #1066.
  - **The floor override also covers a `judge_unavailable` no-verdict behind the floor (#1065):** `operator_judgment` over a failed repo-checks floor is now offered and taken when the only denial behind the floor is the judge's no-verdict hold (`pipeline::judge_absent_behind_floor`), so benched judge seats no longer deadlock the gate. The receipt, the run and the delivery carry both layers: `floorOverride` and a `judgeStandIn` record labelled "judge: operator (no judge seat available)". A judge that ruled and every other denial still refuse it; QE acceptance stays required.
  - **The repo-checks floor decides by exit codes and a per-repo build guide (#1066, DES-FLOOR-V2 + DES-BUILD-GUIDE):** head test output never decides; runner facts are data in `.wicked/build-guide.json` (contract v1, `schemas/build-guide.v1.json`), read from the base tree only, with detection as the floor when no usable guide exists and the union of guide and detected checks when the guide is stale. The base is exported from raw blobs, JUnit is read by a real XML parser, and `floor probe` runs the guide's `install` check first in every fresh copy. Wire: `repoChecksEvaluated` carries typed `RepoCheckRunJson` / `FloorCheckDecisionJson` / `FloorGuideStatusJson` / `FloorLogRefJson` in `index.d.ts`.
  - No seat or floor Dockerfile, no seat package pin and no gate-hook protocol changed since 0.15.7, so the seat and floor image tags and gate protocol 3 are unchanged.
- **core-ts 0.15.7** — 2026-10-22 — patch release on main 30ee8ed, carrying #1061.
  - **A failed repo-checks floor's gate takes the operator's own judgment (#1061):** the new gate action `operator_judgment` (napi `confirmGate(run, true, rationale, "operator_judgment")`, the rationale in `amend` and required) overrides a failed floor at its escalation gate through `judge_by_operator`. The gate receipt records `operatorJudges[].floorOverride` (label "floor overridden by operator"), the run carries `RunAssurance.floorOverrides` and the delivery receipt aggregates them. It is refused while any other layer of the gate denies, on team member, tool and deliver steps and at every other gate; it never stands in for the judge, and QE acceptance stays required.
- **core-ts 0.15.6** — 2026-10-20 — patch release on main 0e68d7c, carrying #1054, #1055 and #1056.
  - **A `judge_unavailable` gate can re-run its judge (#1054):** the new gate action `rejudge` (napi `confirmGate(run, true, undefined, "rejudge")`) re-dispatches the unit at its next attempt without running its seat, and a judge drawn from the run's roster as it stands reads the reviewed attempt's output (new event `judgeRerunRequested`; read `rejudgeReadiness(runId)`). It is never an operator judgment, and it is refused at any other gate and when no judge seat is eligible.
  - **The gate-hook relay judges a killed gate hook once more and records every refusal (#1055):** a hook ended by a signal before it answered is run once more only when the unit's decisions log shows it left no verdict; every other failure is refused fail closed, named, logged and recorded as an infra deny. **The gate protocol is now 3**: a hook binary without the new exit 3 (unrecorded decision) is refused before a seat launches.
  - **A container seat's cargo builds within the seat's memory limit (#1056):** `SEAT_TOOLCHAIN_BUILD_ENV` gives seats `CARGO_BUILD_JOBS` (runtime CPUs, at most 2), no dev/test debuginfo and no incremental state; a value the operator sets in the daemon's environment wins.
- **core-ts 0.15.5** — 2026-10-20 — patch release on main 9173631, carrying #1045, #1046, #1047, #1048, #1049, #1050 and #1051.
  - **A container seat reaches the hosts `WICKED_SEAT_EGRESS_HOSTS` names (#1046):** each gateway provisioning replaces the CONNECT allowlist with this daemon's `WICKED_SEAT_EGRESS_HOSTS`, instead of serving the list the first daemon persisted in `config/gateway.json`.
  - **An operator retry re-runs a failed floor once on an unchanged tree (#1047):** a plain approve at the escalated unit's gate arms one fresh run of the repository's checks (`RepoChecksReport.recheck`, new `floorRecheck` event); the automatic floor round keeps the carry-forward.
  - **Delivery-only acceptance items are DEFERRED to the deliver gate (#1045):** the reviewer answers `ITEM <n>: DEFERRED` for criteria that need CI on the PR, the PR body, a merge or a release; a DEFERRED item never fails the unit, and the deliver gate card lists each one for the operator.
  - **A seat's cargo cache outside its tmpfs HOME is pinned by tests (#1048):** a unit test pins `CARGO_HOME`, its read-write bind and the landrun grant; a live test fetches this repository's lockfile into the host cache. Cache table keyed by toolchain (`SEAT_TOOLCHAIN_CACHES`); policy unchanged.
  - **agy container seat: image, headless carrier and stream-json (#1049), and its Gemini API-key sign-in through the gateway's Gemini route (#1051):** agy stays benched (`enabled_for_council = false`, `seat_eligible_for_work = false`). Every seat image's tag changes, so each rebuilds once on first use.
  - **The repo-checks floor's scratch leaves the run worktree (#1050):** the floor's `HOME`, caches and `CARGO_TARGET_DIR` move from `<worktree>/tmp/wicked-checks/` to a per-run leaf under `<worker home>/repo-checks/<repo key>/<run key>/`, capped per repository by `WICKED_REPO_CHECKS_CACHE_CAP_GB` (default 20) and deleted with the run's worktree.
- **core-ts 0.15.4** — 2026-10-19 — patch release on main 81ca87b, carrying #1041 and #1042.
  - **A claude container sign-in reads the token from claude's output; one paste (#1041):** the login script runs `claude setup-token` under util-linux `script`, captures its output to an owner-only file on the login container's tmpfs, and replays it to find the `sk-ant-oat` token row, so the operator pastes only the browser's authorization code. When the token cannot be read, it falls back to the paste prompt unchanged.
  - **A claude seat in a container can work in its own worktree under `~/.wicked/repos` (#1042):** once the container floor arms a claude unit, both fence carriers are narrowed to the container's mount plan: a fenced directory with a working root strictly under it drops its blanket rule and denies every other mounted entry under it by name; the host floor, state-home, credential-file and Bash-verb rules are unchanged.
- **core-ts 0.15.3** — 2026-10-19 — patch release on main c1b0716, carrying #1039.
  - **claude sign-in in studio's terminal survives the modes claude leaves on (#1039):** after `claude setup-token` the login script turns off mouse reporting, the kitty keyboard protocol, modifyOtherKeys and synchronized output, and strips escape sequences from what it reads, so terminal-query answers, mouse reports and escape bytes no longer pollute the pasted token. A refusal names the check that failed (by category, never any part of the paste).
- **core-ts 0.15.2** — 2026-10-18 — patch release on main 531030a, carrying #1034, #1035 and #1036.
  - **Team members read the repository, read-only (#1034):** each member turn gets the tree it is about, written into a private per-turn directory and mounted read-only into its seat container; `member.joined` gains `repo_view: "read_only"`.
  - **A claude container sign-in keeps the whole `claude setup-token` token (#1035):** the login script reads a bracketed paste across the wrapped rows, so a wrapped copy no longer lands a truncated token; an empty paste says so instead of the OAuth-record wording.
  - **Leftover member views are swept at startup (#1036):** engine startup removes views older than 24 hours that no live turn holds (on unix, only when it can take the view's lock exclusively).
- **core-ts 0.15.1** — 2026-10-18 — patch release on main d588271, carrying #1030, #1031 and #1032.
  - **A container claude seat runs what the gate hook allows (#1030):** the relayed hook answers an allowed call with an explicit PreToolUse `permissionDecision: "allow"`, so claude's own permission flow no longer refuses it in a `-p` session. Deny still denies.
  - **A step's creator is never offered as its own monitor (#1031):** the creator is dropped from the monitor candidates before admission, so studio no longer shows "<seat> could not watch" for it.
  - **Absolute fence rules use the `//` anchor (#1032):** claude reads a single leading `/` as relative to the settings source, so the engine's absolute Read and Edit deny rules matched nothing; they are now spelled `//abs/path`.
- **core-ts 0.15.0** — 2026-10-18 — minor release on main fe964d1, carrying #1021, #1022, #1023, #1024 and #1025.
  - **Team members run again (#1021):** a member turn is a read-only one-shot session in its seat's container (brokered sign-in, gateway-only egress), not ACP.
  - **Presets hand their read steps to the team (#1022):** bug triage, capture-learnings churn and hotspots, learn research and mcp-server source discovery run on a member seat. With no distinct signed-in seat they run on the PA, disclosed.
  - **Container seats reach their run's estate (#1023):** a unit's MCP token carries its estate scope, `Core.resolveEstateScope` resolves it for crew's broker relay, and a seat on the gateway MCP route gets `WICKED_ESTATE_BROKER=1`.
  - **No vendor impersonation (#1024):** the broker makes no token request of its own; codex, pi and opencode renew through their own CLI in an isolated home, and claude seats sign in with a pasted `claude setup-token`.
  - **Seat-credential guard (#1025):** every credential injected into a seat is registered, and work whose new objects contain it (raw or base64, in contents, names or commit messages) is refused before delivery.
- **core-ts 0.14.2** — 2026-10-18 — patch release on main e0d80f5, carrying #1019.
  - **opencode through the gateway (#1016):** an opencode seat's model is pinned to a provider the config routes to the agent gateway, and the CLI's own model-catalogue fetch and autoupdate are off, so every model call goes through its gateway route instead of dying on ECONNRESET.
  - **Any repeated crash benches (#1017):** a unit's failure signature is the runner's exit status plus its last meaningful output line, so ECONNRESET, TypeErrors, segfaults and panics bench a seat, not only lines that say "error".
- **core-ts 0.14.1** — 2026-10-17 — patch release on main 9e943d5, carrying #1012, #1013 and #1014.
  - **Seat sign-in refresh:** the broker's refresh sends the provider CLI's User-Agent, so Anthropic refreshes stop failing (#1012).
  - **Container QE unit:** the seat image installs wicked-ledger under `/opt/wicked-ledger`, so a container seat's QE unit resolves it (#1013).
  - **opencode and repeated failures:** opencode seats reach their own server on loopback, and a seat that crashes repeatedly is benched (#1014).
- **core-ts 0.14.0** — 2026-10-17 — minor release on main 8566071, carrying #994, #995, #996, #998, #999, #1000, #1001, #1002, #1003, #1004, #1005, #1006 and #1007.
  - **Container floor seats:** claude's gate hook is a relayed command hook (#994); codex's ChatGPT seat uses its own provider (#995); a copilot seat always names its model (#996), and uses its account's Copilot API host and models (#1002); `sandboxPosture` names the seat container (#1001).
  - **Review and judging:** an evaluator unit's judge rotation excludes the work's creators, with a disclosed fallback (#1003); a reduced team run may review on its creator seat (#999); each triage judgement runs under its own session id (#1000).
  - **Boundary findings:** a monitor cannot withdraw a boundary finding, and every path that cleared one waits for the operator, with the hold vaulted (#1004, #1006).
  - **Plans and QE:** a plan with no creator step takes no deliver step (#998); the QE unit's temp is a root its fence admits (#1005).
  - **Estate:** wicked-estate 0.30.0, so operator memories are recalled in every project (#1007).
- **core-ts 0.13.1** — 2026-10-16 — patch release on main, carrying #986.
  - **Host-side sign-in:** codex, pi and opencode run their own native login on the host, inside a throwaway isolated home (file storage, never the keychain), so the browser's localhost callback works. The credential is ingested into the broker as before, and the seat container still sees only placeholders. copilot uses GitHub's device code. claude is unchanged.
- **core-ts 0.13.0** — 2026-10-16 — minor release on main dfcdedd, carrying #981, #982, #983, #984, #980 and #979.
  - **Container sign-in for every seat:**
    - codex (#981): its config home is created before the device login runs.
    - pi (#982): subscription sign-ins for Anthropic, ChatGPT and GitHub Copilot.
    - opencode (#983): API keys, ChatGPT and Copilot, read through `auth export`.
    - copilot (#984): BYOK on the Copilot route.
    - Each sign-in has its own broker file and gateway route, and the seat holds only placeholders.
  - **Security:** each model route admits only its own agent's seats. Before this, any seat's key was accepted on every route.
  - **Presets (#980):** built-in workflows carry `title`, `summary` and `use_when` (DES-CHAT-FIRST-001 C2).
- **core-ts 0.12.1** — 2026-10-16 — patch release on main fd83177, carrying #976 and #971.
  - **Host floor routing:** seats the host floor refuses for governed work (anything but claude and a bounded codex) are benched for governed work, with a reason naming the fix. They are no longer routed a unit and then refused. They can still judge, triage and vote, which run ungoverned. `Core.worktreeBenched` reports the bench (`governed_only`).
  - **Decision councils:** ballots follow the seat floor (#971).
- **core-ts 0.12.0** — 2026-10-16 — minor release on main 97ab97b, carrying C5 (#950), with #958, #962, #963, #964 and #965 folded in.
  - **Breaking:** governed seats default to the container carrier and ACP is removed from the seats. `WICKED_SEAT_FLOOR=host` keeps the labelled interim host floor, where only claude and codex may run governed.
  - **Ask tool:** in-turn questions return through the MCP `ask` tool (agentgateway), the ask frame names the asking seat, and opencode seats get the tool.
  - **Judges and triage:** agent judges, validator authoring and triage follow the seat floor.
  - **Codex:** the container floor keeps codex on repository runs.
  - Also includes the estate 0.29.3 pin (#974). Crew pins it in 0.13.0.
- **core-ts 0.11.3** — 2026-10-15 — patch release on main e231ba8, carrying #967 (core#960: a run whose
  contract requires QE acceptance gets a `test` step after its last tree change, whatever its band) and
  #972 (core#969: Approve at `judge_unavailable` judges a team run's PA step instead of re-running it;
  core#929: `NO CHANGE NEEDED` declares only when it opens its line; core#970: no engine text in a
  seat's answer, engine notes on their own line, and a short human-confirmed chat answer passes the
  substance floor). A patch: no surface change.
- **core-ts 0.11.2** — 2026-10-15 — patch release on main 42b9ddc, carrying #966 (core#957: a diagnostic
  line no longer kills the thread that writes it). In a Node host the addon's stderr is a non-blocking
  pipe. When its reader lagged, std's `eprintln!` panicked on EAGAIN and the panic message was lost, so a
  unit worker died with its result (the run hung in `executing`) or the actor died (`core actor stopped`).
  Several concurrent unattended runs made it likely. A patch: no surface change.
- **core-ts 0.11.1** — 2026-10-15 — patch release on main 2835fb2, carrying #952 (QE acceptance on
  engine-made launches: `LaunchSpec` QE fields, `Core.setQeAcceptanceOff`), #953 (a benched or unavailable
  judge gets a disclosed fallback judge), #956 (`Core.qeReviewersAdmitted`: a whole roster's QE reviewer
  admission against one routing snapshot, off the Node thread) and #955 (core#951: a shell read meets the same
  read boundary as the Read tool on every carrier's shell tool; pi's `bash` and codex's `shell` no longer skip
  the shell fences). A patch on purpose: every surface change is additive (new methods and optional fields),
  and a shell read the boundary refuses is advisory, as a refused Read is.
- **core-ts 0.11.0** — 2026-10-14 — minor release on main e11232c, carrying #946, #947, #948 (C6).
  A **minor** bump on purpose: C6 changes the container floor's operator surface. A container seat
  now runs on the credential the user signed in with in the agent's login container, the
  `WICKED_SEAT_CREDENTIAL_<CLI>` override is removed, and an agent with no usable sign-in is refused
  before its seat starts with the new `agent_signed_out` reason (read as a "not signed in" seat
  refusal: benched and failed over). A closed sign-in tab no longer blocks later sign-ins (login
  containers are named after their session and stopped before the volume is read or removed), and
  `seat-login argv copilot` refuses up front (#948). The engine knows the `artifact.theme` editor
  permission, so protocol-2 first-party editor cards start again (#946), and the built-in
  `editor-plugin` workflow builds protocol 2 (#947).
- **core-ts 0.10.0** — 2026-10-14 — minor release on main ce6ada4, carrying #927, #930, #931, #932, #938
  (the container seat floor, opt-in), #939 (#933 + #937), #940 (#934), #941 + #943 (#936), #942 (#935), #945 (seat-login test isolation; the broker lock unlocks before close).
  A **minor** bump on purpose: the container seat floor lands (opt-in `WICKED_SEAT_FLOOR=container`;
  the host floor is unchanged by default): governed seats run in a hardened OCI container started
  through the engine's trusted launcher from a read-only floor image (#927, #930); agentgateway is
  every container seat's only egress, with per-unit keys and broker-held credentials (#931);
  container units run each CLI's own headless JSON mode and resume the run's session per seat and
  posture (#932); and a seat signs in once per agent through a login container whose credential the
  broker holds (`wicked-core seat-login argv|ingest|status|sign-out|refresh`, #938; crew's routes in
  wicked-crew#1006). Run-blocker fixes: evaluator failover never re-picks a failed or author seat, a
  reassign is honoured or refused, and the judge comes from the run's seats (#939); a run whose
  contract requires a distinct evaluator always plans one (#940); an ACP bridge the engine keeps
  alive is never a unit's background work, so a wrapped unit closes when its CLI exits (#941, #943);
  and codex's own sandbox admits the unit's declared write roots, on ACP (`additionalDirectories`)
  and wrapped (#942).
- **core-ts 0.9.10** — 2026-10-13 — patch release on main bf5692d, carrying #920, #921, #923, #924, #925.
  **Security (#924, fixes #922): outside-worktree write bypass closed.** The Bash write-target scan judged each
  target word as spelled, quotes included, so a quoted, escaped or `$HOME`/`${HOME}` write target outside the
  worktree (`echo x > "/outside/f"`, `tee "…"`, `mkdir -p "…"`, `cp`/`mv`/`dd of="…"`, `sh -c '… > "…"'`,
  `cd "<out>" && …`, `\/abs`, `"../outside/f"`) resolved to a path inside the worktree and was admitted by the
  boundary. Targets are now judged as the shell resolves them, and those writes are denied. **Behaviour change:**
  a write target the gate cannot resolve without running the shell (`$VAR`, `$(…)`, backticks, globs, brace
  lists, `~user`, `sh -c` with outer expansion) is now refused on every posture instead of admitted (an advisory
  deny: the call is blocked and audited, and the seat is asked to spell the path literally). The same fix
  ends a false deny of quoted in-scope targets (`mkdir -p "<qe-ledger>/evidence/x"`).
  #921: governed claude seats load the worktree's `CLAUDE.md` again (the tree is passed as an additional
  directory with `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1`; repository hooks, settings and MCP servers stay
  off, per #916). #920 `Core.worktreeBenched` and #923 `Core.qeReviewerAdmitted`: pure predicates for crew's
  roster (A5 work admission, A4 QE reviewer), additive and feature-detected.
  #925 (crew#998): a governed unit on a seat admitted to ACP input governance (any seat but claude) whose ACP
  session cannot start, or drops mid-turn, now fails with the cause (`acpFallback` kind `governed_requires_acp`)
  instead of falling back to the wrapped carrier, which ran it unchecked. Pair with agent-acp-bridges 1.3.0
  (published; ships the `pi-governance` gate), otherwise pi units on an install without the
  gate stop running on pi (they fail over to another seat) instead of running unchecked.
- **core-ts 0.9.9** — 2026-10-12 — patch release on main 3978a78, carrying #917 (QE acceptance on every seat): the
  engine runs the QE reviewer itself as a fresh, isolated worker session inside the QE unit's attempt (directive
  `accept --phase evidence`, then a reviewer turn handed only the evidence path, its verdict bound to a per-turn
  `WICKED_QE_REVIEW_SESSION` nonce), on the run's own seats (distinct non-author first). When no reviewer is possible
  the unit parks at `qe_reviewer_unavailable`, where the operator's approve is the judgment, labelled "judged by
  operator". Needs wicked-garden 12.54.0+ (`accept --phase`); an older garden fails closed (`invalid`).
- **core-ts 0.9.8** — 2026-10-12 — patch release on main 0cfc91e, carrying #909 (editor `mcp.session` permission,
  granted per editor build at install consent; no global allow), #910 + #915 (POL-2101 "check the chosen stack's
  built-ins first", boot-seeded from the `stack-builtins` pack), #913 (opencode 2.x governed; admission pin moves to
  opencode v2.0.25) and #916 (governed seats never load a repository's own agent configuration: opencode runs with
  `OPENCODE_DISABLE_PROJECT_CONFIG=1`, claude workers with no project setting sources; repo CLAUDE.md/AGENTS.md no
  longer auto-load on governed seats).
- **core-ts 0.9.7** — 2026-10-11 — patch release on main 961990d, carrying #907 (operator rulings 19:00Z): an
  operator approve at a `judge_unavailable` gate IS the judgment (the unit is done; the receipt records
  `operator_judge`, judge `operator:<actor>` and `operatorJudges {by, at, note, reason}`, aggregated on the
  delivery receipt); `judge_unavailable` wins only when no other layer denied; team steps are excluded.
  opencode is opt-in in the judge and council pools.
- **core-ts 0.9.6** — 2026-10-11 — patch release on main 961c10c, carrying #904 (learn E2E F-LEARN-2, run
  55a1fac3): the gate pre-check accepts "Ask a follow-up" on a conversational step of a floor-filled plan,
  so the learn walkthrough loop (#899) works on the final stack.
- **core-ts 0.9.5** — 2026-10-11 — the train's final core-ts: npm release on main, carrying #898, #899 and #902
  (wicked-crew#972, operator-approved invariants). (1) An evaluator, a review re-seat and every judge
  (inline and bus) exclude EVERY seat that built any part of the work (`WorkUnit.authored_by`,
  `work_authors`), so a reassigned creator never reviews; with none left the gate escalates explicitly.
  (2) A build step whose own tree is unchanged against its dispatch baseline cannot pass the code-evidence
  floor unless it says `NO CHANGE NEEDED`. (3) codex seats are benched on worktree-bound runs (wicked-core#769:
  its forced approval policy has no approver), with a plain reason; opt out with `WICKED_CODEX_WORKTREE_OK=1`.
  (4) **#902**: a judge answer with no PASS/REJECT verdict escalates to the human as `judge_unavailable`
  ("judge gave no verdict") instead of rotating to another judge (no verdict shopping), and never records a
  REJECT that cancels the run (the crew 0.9.7 known issue).
  **#899** (learn): the walkthrough is a multi-turn loop: a send-back between steps re-runs the
  conversational step with its conversation history.
- **core-ts 0.9.4** — 2026-10-11 — the train's final core-ts: npm release on main, carrying #893, #894,
  #895, #896 and wicked-estate 0.29.2. **#893 + #894 + #895** (the editor E2E's `judge_unavailable`):
  when the run's own seats are all parties, the judge pool reaches every other enabled seat (#893);
  the default judge's pool is the run's own seats again (#894), and an all-refused outside judge falls
  back to the pre-#893 skip (#895). **#896** (learn E2E F-LEARN-1): the `learn`
  preset's author computes claim ids. **wicked-estate 0.29.1 -> 0.29.2** (estate#331): repair of
  orphaned and scratch consolidation summaries, kind-based Working expiry, and K3, the knowledge
  proposal type.
- **core-ts 0.9.3** — 2026-10-11 — npm release on main, carrying #886 and #890 (with #888 and #889,
  already in 0.9.2). **#886**: the `learn` built-in preset — learn a topic or event into the repository
  as knowledge. **#890 + this release**: wicked-estate 0.28.0 -> 0.29.1 (`--readonly` creates no store,
  wicked-crew#931; Working-tier TTL and consolidation; 0.29.1 fixes a consolidation scope leak in 0.29.0).
- **core-ts 0.9.2** — 2026-10-11 — npm release from `release-0.9.x` (main 4a4d396 + #888), carrying #884, #885,
  #888 and #889 (and NOT #890: estate 0.29.0 waits for 0.29.1, which fixes a consolidation scope leak).
  **#889 (wicked-crew#951, #881)**: the QE unit runs garden's pipeline into its own roots (the
  deliverable-roots posture), so a fenced QE seat can finish its verdict. **#888**: a council seats
  `WICKED_COUNCIL_SIZE` members (default 3) drawn at random from the eligible seats with a recorded seed,
  spawns are staggered (`WICKED_COUNCIL_SPAWN_STAGGER_MS`), and the receipt carries the seats and seed.
  **#884**: wicked-estate 0.27.0 -> 0.28.0 (Lineage/BlastRadius paging). **#885** (CI only): a maintenance release below npm's
  `latest` publishes under `release-<major>.<minor>`.
- **core-ts 0.9.1** — 2026-10-11 — npm release on main d74c35b, carrying #880 and #878 on the 0.9 line.
  **#878 (wicked-crew#951)**: the QE unit records its verdict in the run's own ledger
  (`WICKED_QE_LEDGER_DIR=<evidence root>/.wicked-qe`, admitted at the worker boundary), the same fix
  core-ts 0.8.5 carries on the 0.8 line. **#880**: wicked-estate 0.26.0 -> 0.27.0.
- **core-ts 0.9.0** — 2026-10-11 — npm release on main 196c08b, carrying #871 (X-MIG M11, core D).
  **Breaking (minor on 0.x):** operator workflow drop-ins are retired. The engine no longer loads
  `$WICKED_WORKFLOWS_DIR` / `~/.config/wicked-core/workflows`; it names each leftover file once at boot,
  and none of them runs (save a preset instead). `resolve_workflow_def` resolves presets, then
  runtime-registered defs, then refuses with the known names. `WorkflowRegistry` holds runtime defs only.
  The built-in `feature`/`bug`/`migration` defs and the repo's `workflows/` are gone; every built-in is a
  preset. `gate-phase` saves a gated preset that keeps its base's required instruments
  (`Preset.required_instruments`, `put_preset_requiring`, `gated_preset_name`). The deny-policy phase
  check reads every scope's preset step ids. Crew pairs it with wicked-crew#955 (no overlay
  reads or writes; `POST /workflows` answers 410).
- **core-ts 0.8.4** — 2026-10-11 — npm release on main tip b75b4ab, carrying #872 and #876.
  **#872 (X3)**: `editor-plugin` is a built-in preset (create an editor plugin; a delivering run puts
  deliver before its install dry run). **#876 (wicked-crew 0.9.4 release smoke, F-SMOKE-004)**: a
  judge seat the fold benches for a refusal stays on the session. `apply_step_result` adopts the
  stored benches right after the fold, so its pre-fold copy no longer drops them and the next unit's
  judge stops rotating onto the benched seat.
- **core-ts 0.8.3** — 2026-10-10 — npm release (tag on 774994b, main after #873), carrying #869 and
  #873. **#869
  (wicked-crew#944)**: the sessions-detail fold (`list_projects`, behind every `GET /runs` and
  `GET /runs/:id`) reads the work units once and groups them per session
  (`domain::units_by_session`) instead of re-parsing every unit once per session, so a run read is
  linear in the store, not O(sessions x units), and no longer starves `/health` on a long-lived home.
  **#873**: the wicked-estate crates move from 0.24.0 to 0.26.0 (the estate pin the engine and the
  binding build against).
- **core-ts 0.8.2** — 2026-10-10 — npm release on main tip 4deb15d, carrying #864 and #866.
  **#864 (X-MIG M1, core#649)**: `bug` is a built-in preset (triage → `understand`, reproduce →
  `test_plan`, fix → `build` with the retired-behaviour sweep instructions, verify → `test`;
  `qe_acceptance` kept); the PA scopes it first and floor fill applies. **#866 (X-MIG M12)**:
  `mcp-server` is a built-in preset (its nine phases as data; security-review is a catalog `review`
  keeping `wicked-garden-platform-security-engineer`; install gated `consent_before`), and a
  delivering run's deliver step goes before a terminal consent-gated Tool `run` suffix (its dry run
  when that is the step right before it), the anchor keeping its own dependencies.
- **core-ts 0.8.1** — 2026-10-10 — npm release on main tip a49c63e, carrying #867. **#867
  (wicked-crew#933)**: the engine's origin fetch (the run-base mint and the pre-deliver lift)
  authenticates an Azure DevOps origin with the daemon's own credential (`AZURE_DEVOPS_EXT_PAT`,
  or the `CREW_ADO_*` service principal through an Entra token), the same one-command
  `Authorization` header the crew deliver script uses: handed to that one `git fetch` through
  `GIT_CONFIG_*` (ambient extra header reset, scoped to the canonical repository URL, no
  redirects, credential helpers, hooks and traces off), fetching the canonical URL into origin's
  tracking refs. The lift on an Azure DevOps origin is decided and re-verified instead of skipped.
- **core-ts 0.8.0** — 2026-10-10 — npm release on main tip 026112f, carrying #860. A **minor**
  bump on purpose: **#860 (X-MIG M9, core#649)** makes `interactive-chat`, `interactive-draft` and
  `interactive-edit` built-in presets (repo-less `produce` plans; the PA rates RISK first; every
  agent step runs `wicked-garden-draft`, always required). A crew that still registers those defs
  and composes its own deliverable floor (any crew before wicked-crew#938) must not resolve it, so
  no `^0.7.x` pin does; crew pins `^0.8.0` together with #938.
- **core-ts 0.7.49** — 2026-10-10 — npm release on main tip 666319b, carrying #861. **#861
  (QE-IN-APP-WORKFLOWS)**: `feature`, `bug`, `migration` and `mcp-server` (defs, JSON mirrors and
  the `feature`/`migration` built-in presets) require `qe_acceptance`. The impact scorer gains a
  complexity dimension (changed lines, branch lines, changed symbols) and a novelty dimension (new
  or unindexed files, new dependencies, new public symbols, low git history). The run's QE unit
  decides from the run's actual diff, and waives only when every dimension is in its lowest band
  (score <= 20, no complexity or novelty points); a later tree-changing unit revokes a waiver. The
  decision rides `RunAssurance.qe`, every receipt and the new `qeAcceptanceDecided` event.
  `LaunchOptions.skipQeAcceptanceReason` (a non-empty reason, labelled everywhere) and
  `forceQeAcceptance` (additive) are the operator's explicit word; either one on a run that does not
  require QE acceptance is refused.
- **core-ts 0.7.48** — 2026-10-10 — npm release on main tip 026ece3, carrying #858, and recording
  that the `core-ts-v0.7.47` tag (f868e35) also carried #855, #856 and #837, which merged before
  #859. **#858 (X-MIG M9 prerequisite, core#649)**: `LaunchOptions.deliverables` (additive) lets a
  plan or preset launch declare the paths its run must write; they join the last creator step's
  `required_deliverables`, so the engine's deliverable floor judges them. They are refused with
  neither a plan nor a preset, on a plan with no creator step, and for a blank path; a whole-plan
  edit at the initial gate keeps them. **In the 0.7.47 tag**: built-in presets
  `capture-learnings` (#855, M7: the capture step `writes_nothing`), `steering-author` (#856, M8:
  propose `writes_nothing`) and `domain-extraction` (#837, M6: the coverage judge as shipped
  is a self-verifying evaluator, so the run is not code work and floor fill adds no `build`).
- **core-ts 0.7.47** — 2026-10-10 — npm release on main tip bf36b03, carrying #854 and #857.
  **#857 (wicked-crew#720)**: the state-home registry classifies crew's `artifacts/` (each run's
  final-codebase zip). Workers are denied it, and intake no longer refuses a launch once it exists.
  **#854 (core#649 option A, core#846)**: `PlanStep.writes_nothing` and an empty SCOPE scoring 0 for
  a plan that writes nothing; `security_review` on a non-code plan is refused at plan time
  (`security_review_on_non_code_plan`), and a mid-run raise fails the run.
- **core-ts 0.7.46** — 2026-10-10 — npm release on main tip adc661a, carrying #851 and #852.
  **Assurance contract (#852, core#850; codex audit EX-01, EX-02, EX-05)**: a workflow's
  `required_instruments` (`distinct_evaluator`, `judge`, `qe_acceptance`; default the first two)
  and the explicit `LaunchOptions.reducedAssurance` opt-in (waives only the first two) are the
  run's contract, on `sessionStarted.assurance {mode, required}`. Two DEFAULT changes: a
  creator-seat evaluator is refused (at distribution, `NoEligibleSeat`, and in the gate fold,
  denial source `same_seat_evaluator`) unless the run is reduced, and a gate whose required judge
  was skipped holds (`judge_unavailable`). An evaluator pass that errors denies
  (`evaluator_error`). `gateEvaluated.assurance` and `deliverLiftEvaluated.assurance` carry the
  receipt `{mode, required, ran, skipped[{instrument, reason, detail}], creator, evaluator, judge,
  tree, attempt}`. estate's `evidence` CLI verb is fenced as a write. **estate 0.24.0 (#851)**.
- **core-ts 0.7.45** — 2026-10-10 — npm release on main tip e1f4722, carrying wave 4's CO-1 slices
  plus the CO-2/CO-4 merges since 0.7.44: #816, #818, #821-#836 (#829 reverted by #833), #838,
  #839, #841-#845, #847 and #848. Wire changes are additive. **New core-ts surface**:
  `Core.hostBoundary()` (#845, core#678) — `{platform, armed, tool, reason, reasonText,
  unsandboxedOptIn, verifyFloor: contained|uncontained|refused}` from the repo-checks floor's own
  cached execution probe; `unitTranscript(unitId, attempt?)` per-attempt transcripts (#822, core#791).
  **Events**: `acpTurnSettled` / `acpProcessRestarted` (#826, core#762/#418); the consent gate's
  three choices with exact write targets (#823, core#820). **Seats**: pi admitted to ACP input
  governance (#830, core#563); read-only codex units check in a scratch with the network and
  copilot runs under `--deny-tool write` (#834, core#503/#366); may-vote split from may-work,
  `seat_eligible_for_work` (#835, core#572); an ACP codex seat with an enabled MCP server is
  refused and agy's API-key/Vertex credentials are pinned (#825, core#660/#585). **Floors and
  gates**: a guarded verify floor runs on a clean checkout of the guard's tree (#842, core#417);
  Send back on a judged Tool unit rewinds to the creator (#838, core#753) and hands it the
  evaluator's pinned edit (#844, core#432); a non-code run owes no diff-floored `security_review`
  (#847, core#649); subdirectory package checks (#824, core#817). **Governance**: steering rules may
  cite `operator-words` (#836, core#827); evals memory axis (#831, core#397). **Presets**:
  migration and qe-author-tests are built in (#828, #843). **Sandbox**: on Linux the loopback-only
  walkthrough jail refuses AF_UNIX sockets, datagram AF_UNIX pairs and io_uring (#845, core#703).
- **core-ts 0.7.44** — 2026-10-09 — npm release on main tip 5e32cce, carrying #811, #813 and
  #814. Wire changes are additive. **Floor fix (#811, core#782)**: approving a read-only phase's
  repo-checks floor gate with a note arms `requestedRerun{mode: floor_fix, fix{note, seat}}` — a
  seat distinct from the phase's makes the note's fix, only the floor re-runs, and the verdict
  stands. **Per-phase worker pool (#813, core#810)**: `PhaseDef.pool` (default 1, `1..=4`; a plan
  step may only lower it, `pool_raised`; a user workflow refuses a pool above 1) seats one creator
  plus up to `pool − 1` monitors from distinct signed-in instances, re-filled at dispatch after a
  failover. A shortfall is seated short and disclosed, never refused: `unitDistributed.pool`
  (`UnitPoolSeatingJson | null` — `requested`, `seated`, `monitors`, `missing`, `shortfall`), the
  unit's `pool_seating`, and team `step.claimed.monitors`. No shipped catalog entry sets a pool.
  **Stale plan revision (#814, core#812)**: answering a `plan_approval` gate whose revision a newer
  one superseded re-opens the gate on the current revision instead of failing the run.
- **core-ts 0.7.43** — 2026-10-09 — npm release on main tip 35e7dfb, carrying #796, #792, #793,
  #800, #806, #805, #807 and #808. Wire changes are additive. A `team_dispute` pause names its
  answers: `awaitingHuman.choices` + `recommended` (#796, core#759), plus `findingIds`, the
  unresolved HIGHs it is about (#808). The floor re-runs load-class failures alone, and an
  identical env crash on head and base is `env_cannot_run`; journeys get a check type (#792). New
  `review-loop` guidance pack, RVWL-1001..1004 (#793). The walkthrough recorder is handed
  `WICKED_WALKTHROUGH_JAIL`, and a pinned judge is told the floor decides (#800). wicked-estate
  0.21.0 → 0.23.0: an older graph re-extracts on its next index (#806). **MCP install safety
  (#805)**:
  - New gate `"consent_before"` pauses BEFORE its unit (`awaitingHuman{gateKind: "consent"}`).
    Nothing skips it, and the `mcp-server` install uses it (core#801).
  - Generic Tool units get `WICKED_GARDEN_ROOT`, and the install runs the snapshot's launcher
    under `bash -c` (core#802).
  - Send back on a FAILED Tool unit re-runs that unit only. A new operator-config fence refuses
    `scripts/mcp/install.py`, `wicked-installer`, `<cli> mcp add` and CLI configuration paths
    outside the worktree (core#803).
  - The `mcp-server` and `review-loop` packs are seeded insert-only at boot. The carriers'
    `WICKED_ESTATE_READONLY=1` default satisfies the estate shim's read-only half (core#804).

  **Engine halves of crew issues (#807)**: a nonce-bearing deliver script is judged on its trusted
  `deliver: OUTCOME <nonce> <verdict>` sentinel (crew#739). Roster records carry
  `logout_invocation` (crew#615). Reads into a sibling run's `wicked-worktrees/<id>` are refused
  (crew#634 R7).
- **core-ts 0.7.42** — 2026-10-09 — npm release carrying engine batches 2 and 3, on main tip fd03d31
  (#788, #794). Wire changes are additive. **Batch 2**: Tool phases get `WICKED_RUN_ID`,
  `WICKED_RUN_UNIT`, `WICKED_TREE` and `WICKED_EVIDENCE_ROOT` (#776). The supervisor follows
  `path.repicked`, and an unbound unit summons its members when the PA claims it (#745). A reassign
  on a parked run re-seats in place, and the approve then dispatches once (#773). A vitest behind
  an npm/pnpm/yarn script re-runs alone through its own runner (#781). Prior outputs share one
  96 KiB budget on both carriers, and `Prompt is too long` fails the unit as `prompt_too_long`
  (#754). **Batch 3**: in the gate hook, `lineage`/`traverse`/`hotspots` are read-only estate verbs
  (#729); `applies_to: [tool:Bash]` works (#707); a quoted cat/tee heredoc body is data, and the
  scanner fails closed on two heredocs per line and on here-strings (#552). Each CLI declares its
  credential requirement (#447). New `Core.recordMcpBoundaryEscape` (#669). New event
  `cliUsageUnreported` (#412). An ACP `ok` turn that is only a seat refusal is a worker failure
  (#755). `unitContextInjected.priorUnits[]` gains `deliveredBytes`/`clipped`; the rework note
  needed no crew route change (#554). A red creator floor gets one automatic round with the
  failing tails, `unitReworkAmended.scope: floor_auto_retry` (#651). `WorkUnit` gains
  `instructions`/`amendments`/`structured_description`, and the deliver card is read from those
  fields (#686). New napi methods `vaultValidator`/`approveValidator` (#677).
  `unitReassigned.distinctnessFallback` (#591).
- **core-ts 0.7.41** — 2026-10-08 — npm release for IG1-crew, on main tip f6fc3d1 (#786).
  **IG1-core-2**: the OS-sandbox floor is an admission class the engine honours. A governed unit on
  an `os_sandbox`-class seat (pi, copilot, agy, and codex while its own `--sandbox` is bounded)
  whose floor arms writes the `os_sandbox` ARMED marker before the CLI runs and reports
  `governed: true`. The fold accepts that carrier without a hook sentinel; the #653 no-hook deny
  still holds for the wrapped carrier. A floor that does not arm discloses `governanceUnenforced`
  naming why (`not_a_worktree`, `no_launcher`, `cannot_arm`, …) plus `sandboxUnenforced`. Codex's
  own sandbox counts only when the LAUNCHED argv runs codex with a bounded mode. The team gate
  admits a stdio `[cli.acp]` member by class, with exactly three refusals: no `[cli.acp]`, HTTP
  transport, class none. A codex monitor over a repository scope stays refused until its
  adapter's own sandbox is proven. **IG1-core-3**: the seat roster carries `governance_class`
  (computed, `null` with no record) and `sandboxPosture` carries a `reason`; both additive.
  **ASK-K4 (napi surface removed)**: the warm chat pool is deleted — `chatOpen`, `chatSend`,
  `chatSeats`, `chatList`, `chatHold`, `chatClose` and the idle reaper are gone from the engine and
  the binding. `monitor_ensure` / `monitor_turn` stay. The five `Chat*` CoreEvent variants stay on
  the wire type only until crew drops its `chatClosed` consumers.
- **core-ts 0.7.40** — 2026-10-08 — npm release carrying the engine fixes since 0.7.39, on main tip
  400c897. Wire changes are additive (new optional `WorkUnit` fields `review_rounds`,
  `operator_rulings`, `carried_items` — skipped when empty; new gate kind `review_adjudication`; new
  `gateEscalated.condition` `judge_unavailable`). **Review loop** — core#760 (#777) the evaluator
  is handed a numbered done-when checklist, its prior verdicts, the operator's rulings and the
  latest floor record; core#761 (#780) after 2 send-backs the next NOT PASS opens
  `review_adjudication` (land with carried items / one more round / stop), and a
  `judge_unavailable` denial is its own class; core#765 + core#769 (#783) the write-root witness
  judges content and skips the engine scratch / npm caches, and an in-tool approval refusal
  benches the seat. **Also** — #772 (#774) a judge seat's provider refusal is a seat failure, not a
  REJECT; #515 (#771) agent-socket dirs masked in the jail; #742 (#770) wicked-estate 0.21.0;
  #766 (#768) a vitest head-only failure re-runs as its file alone; #656 (#763) a governed PTY unit
  is refused or disclosed; #749 (#758) a store-less emit never spools under HOME; #747 (#757) a
  single-seat roster scopes its plan; #611/#711 (#756) review-scale fixes; core#753 (#778)
  walkthrough_plan storyline prompt; #708 (#779) ops-watch spellings; #775 the mcp-server drop-in
  and steering pack; rustls 0.23.45 (#751, #752).
- **core-ts 0.7.39** — 2026-10-06 — npm release carrying the **two** engine fixes since 0.7.38, on
  main tip c594c24; both from dogfood run ada5b0aa (crew 0.8.1 / core-ts 0.7.38). Wire changes are
  additive (`stepFailed.failureKind: "timedOut"` is a new variant; old rows read as before).
  **core#744 (#748)** — a creator that hits the turn ceiling opens a `failure` gate (approve = retry
  on the same tree, reassign, reject keeps the worktree); the run is never `runCancelled` by its own
  timeout, a no-operator run FAILS, the plan step's `budget_secs` is lifted on approve, and the
  fail-closed input-governance fold runs on the timed-out attempt too.
  **core#743 (#746)** — a rework attempt's governance record reaches the wire: the decisions-log
  replay (`governanceHookFired`, refusals) runs at the `timed_out`/`cancelled` backstop, and the ACP
  carrier emits `skillsSnapshotHanded` for every reused turn.
- **core-ts 0.7.38** — 2026-10-05 — npm release carrying the **ASK-K core slices** (DES-ASK-TEAM-CHAT-001:
  an ask starts a path — DES-TEAMING-002 applied to studio's Ask entry point) since 0.7.37, on main
  tip 02b08c3. Wire changes are additive (`serde(default)`; old rows read as before); one new event
  type.
  **Authority (#733 T0)** — DES-TEAMING-002 rev 15 (a first-creator PA `PLAN+` may carry `touch`,
  [A-7] re-answered; §8.6 the "crosses into work" row `first_creator`; a gate edit over a held
  proposal is additive or the whole plan) and DES-TEAMING-001 rev 14 (the severity bar is
  target-specific: tree `{high, medium}`, output `{medium}`).
  **PA selection (#734 K1a)** — `LaunchSpec.primary` chosen or random; `path.started.selection`;
  every `owner:pa` unit on the PA; re-pick on a seat-caused failure publishes the new type
  **`wicked.team.path.repicked`** (keyed `pick_seq`) and redispatches as attempt+1.
  **Plan fields (#735 K1b)** — `PlanSteps.monitors.asked` on a user plan; `PlanStep.budget_secs`
  (TightenOnly) threaded to the unit and both carriers as `min(env ceiling, step budget)`.
  **Approve applies held revisions (#736 K2a)** — `confirm_gate(Approve)` at a def/terminal gate
  applies a held plan edit before choosing the cursor unit.
  **Event shapes (#737 K3a)** — `finding.raised.target` (`tree` default | `output`);
  `help.answered.outcome` (`answered` default | `timed_out` | `failed` | `no_member`, `answer`
  nullable, `error`); `member.joined.seat` nullable with a minted `member_id`/`open_seq`;
  `Finding.target` carried through the fold.
  **First creator (#738 K2b)** — a PA change adding the path's first creator step may carry `touch`,
  is scored as an intent score (`path.scored{basis:"intent"}`), unions into `plan.accepted.touch`
  as `pa_scope`, and requires approval in every mode (`gate.opened.reason:"first_creator"`); a
  "Not now" edit keeps the accepted rev and its empty floor and drops the proposal's units; a
  same-id replacement is planned fresh.
  **Output review (#739 K3b)** — the final pass reviews a step's OUTPUT when its tree is unchanged:
  findings cite a line of the answer at the `medium` bar (`finding.raised{target:"output"}`, ids in
  their own namespace), re-confirmed against the shown text; help turns publish their outcome; the
  absent reviewer is on the record; the runner hands the output to the supervisor in-process.
  **Boundary renderer (#740 K3c)** — `[team advice]` renders a non-answered help by its outcome and
  the PA's own `plan.refused`; answers first, by priority, carried across the seat's windows;
  `step.completed.answers_presented` (optional) says the block reached a seat turn.

- **core-ts 0.7.37** — 2026-10-04 — npm release carrying the **six** engine fixes since 0.7.36, on
  main tip `0f419c3` (the defects the dogfood run and the reel takes found). No wire shape changes.
  **Seat-specific auth (#721, #718)** — an ACP turn refused with `data.errorKind:
  "authentication_failed"` (an expired OAuth session) is an auth refusal like `-32000`: no
  single-shot fallback, the seat is benched and the unit fails over to an eligible signed-in seat.
  A retried launch failure that only that seat's carrier meets offers reassignment by name instead
  of "Another CLI meets the same environment".
  **A refused write after a passing floor (#725, #716)** — a blocked filesystem-boundary write
  (`engine:filesystem-boundary-write`) on a unit whose deterministic floor ran and passed is
  disclosed as `workerToolCallDenied`, not a denial. The `boundary_deny` prompt says Approve
  re-runs the phase and why this refusal denied.
  **Post-build role (#722, #712)** — Neutral, non-code steps after the build (floor-inserted
  `test_plan` / `design`) carry a `PHASE ROLE:` preamble: not the creator, writes refused,
  creator-addressed context is input.
  **Seeded packs (#723, #709, #705)** — `rules ingest` of `mcp-defaults` / `editor-defaults`
  keeps the boot-seeded rules as stored (approvals and retirements survive). The MCP boot seed
  writes without an explicit batch.
  **Project rules (#724, #698)** — a malformed `crew.run` membership of the run fails its
  project-rule read closed instead of dropping the project.
  **Schemas (#727, #699)** — conformance-rules 1.2.0 (`$id`, title, accepted versions) and
  bundle 1.2.1.

- **core-ts 0.7.36** — 2026-10-03 — npm release carrying the **three** changes since 0.7.35, on
  main tip `694dca4` (R-B of the 2026-09 build plan). All new wire fields are additive. The new plan
  and plan-step fields are `serde(default)`, so an old stored row reads as before.
  **Testing-rule floor (#714 WT-C3)** — the engine reads `plan.compose` testing rules itself
  (`rules_at_phase`, project-scoped) against a plan context it derives: `kinds` from the touch set,
  failing closed to `["code"]` when the run is not teamed. A held rule (`allow_with_conditions`)
  adds floor steps from the closed vocabulary `step:walkthrough` / `step:test` /
  `step:security_review`. An inserted step names its rule in the new output-only `floor_rule`, and
  `plan.accepted` carries `rules` (applied / recalled / overridden). A diff re-score that newly
  fires a held rule raises the floor through `plan.revised{floor_raised}`. A walkthrough pair is
  re-inserted after the last creator step. In manual mode the floor override may remove a
  policy-added step, even in a high-risk band. An unknown obligation refuses the plan and names the
  rule.
  **Event catalog (#715 TR-W3)** — crew's `wicked.crew.watch_finding.raised` / `.cleared` join
  `EVENTS.md` and the bus SPEC block (catalog only, no engine change).
  **Testing starter (#717 WT-C4)** — `crates/wicked-governance/seed/testing` ships TST-1001..1003
  as advisory testing rules for `wicked-core rules ingest`, and `STEERING.md` gains § Testing rules.
  Nothing is boot-seeded. The lockfile re-stamp #713 is packaging only.
- **core-ts 0.7.35** — 2026-10-02 — npm release carrying the **nine** engine changes since 0.7.34, on
  main tip `c98f283`: the held W2 slices and the W3 core slices of the 2026-09 build plan. All new wire
  fields are additive. The new session and plan fields are `serde(default)`, so an old stored row
  reads as before. The event fields (`touch`, `changed`,
  `firedPolicies`, `recommended`) are new keys written by the event serializer, so a consumer that
  ignores unknown keys reads as before.
  **Walkthrough proof (#691 WT-C1, #697 WT-C2)** — the catalog gains the dormant `walkthrough_plan`
  and `walkthrough_review` entries (no built-in preset uses them) and gate protocol 2; a launch can
  name an `evidenceRoot`, and the review's record Tool runs jailed, loopback-only, with its declared
  env, writing under `<evidence_root>/<step>`.
  **Trigger sources for crew's Watchtower (#693 TR-W1a, #700 TR-W1b, #701 TR-W2)** — `plan.accepted`
  carries the accepted `touch` set (capped at 64, with `touch_truncated` and `touch_source`); a
  creator floor's `repoChecksEvaluated` carries the `changed` paths (capped at 200); every hook
  decision carries `firedPolicies` (always present, `[]` when nothing fired), and the
  `ops-watch` pack ships eleven `OPS-WATCH-*` warn rules.
  **Launch-time `excludeSeats` (#695 EP-K3)** — seats named at launch never judge the run, unioned
  into the judge exclusion.
  **Project-scoped rules (#696 DC-S1)** — a rule may name a project and is recalled only for a run in
  that project; rules may `supersede` others; the new `considerRules` binding, and unit claims carry
  the run's project rules.
  **Recommended option on an elicitation (#702 C3-core)** — `elicitationCreated` carries
  `recommended`, the index of the option the producer's own JSON Schema `default` names, and nothing
  else.
  **Editor grants (#704 EP-K1)** — the `editor-defaults` pack (approvals ledger, first-party
  defaults, open defaults; insert-only boot seed) and the `evaluateEditorGrants` binding. Known gap:
  a manual `rules ingest` of a seeded pack resets its approvals ledger (#709, shared with
  `mcp-defaults`). The lockfile re-stamp #694 is packaging only.
- **core-ts 0.7.34** — 2026-10-01 — patch release carrying **one** engine change since 0.7.33, on main
  tip `7e0abf4`. **A seat benched mid-run is never handed another unit of that run, and the bench is on
  the wire (#689).** crew 0.7.45's post-publish smoke (wicked-ci S04, run 36946090323) found it: since
  #590 S5 removed the routing ballots, a seat that reads signed in but cannot work (the smoke's copilot,
  out of quota) was planned onto both review units and dispatched for both. A later unit planned on a
  seat the run has benched is now re-seated before it runs (`unitReassigned`). With no eligible seat
  left, the run pauses on that unit at the dead-seat gate. A crash redrive does the same. The new
  additive event `seatBenched {session, ord, cli, reason, source}` names each in-run bench once, so
  wicked-crew 0.7.46 can keep the seat out of its next launches for a bounded window. No other change
  since 0.7.33 (`d706986`); the lockfile re-stamp #688 is packaging only.
- **core-ts 0.7.33** — 2026-10-01 — npm release carrying the **sixty-seven** engine changes since
  0.7.30, on main tip `00545af`; the last of them, #687, is lint-only (clean under clippy 1.99, no
  behaviour change). Supersedes the never-tagged 0.7.31 (#681) and 0.7.32 (#683) cuts,
  both closed: each time the ship gate re-read the composed stack it sent engine defects back, so
  the train is re-cut on top of the fixes rather than published around them. The largest core-ts
  cut to date, and the engine half of the 2026-09 ship point. Headline, in the order a user meets
  them:
  **A deliver strand never reaches the triage judge, and no judge can re-run the deliver unit
  (#684, ship re-proof N4)** — with an operator present, a refused push fell past the deterministic
  deliver-refusal arm into the LLM triage, whose `retry` pushed a second time with no gate. A
  strand now takes the terminal path on every `human_confirm`, and any triage `retry` of the
  deliver unit is forced into a human escalation.
  **The deliver gate states what will actually happen (#684, ship re-proof N3)** — the prompt
  leads with the workflow's own gate card, claims only the commit and push, and renders no raw
  ` ||| ` separator, so on a non-GitHub origin it no longer says both "no pull request can be
  opened" and "opens a pull request".
  **The deliver gate's "base unchanged" line names the base, not the run branch (#682)** — the
  lift's `Unchanged` arm reported the worktree `HEAD` as `base_before`, so on a deliver RETRY (any
  attempt after a phase committed) the one sentence whose job is to assure the operator the base has
  not moved stated the run branch's SHA, on the consent surface for the only irreversible action —
  and `outcome: unchanged` arrived with `base_before != base_after`. Both base fields now name the
  base on every arm, by construction.
  **Governed workers load no ambient MCP server and every MCP call is denied (#657)** — the
  isolation lives in `src/mcp_isolation.rs`, and #660 closed the three remaining carriers (a
  council ballot, a copilot seat, a codex seat).
  **A governed claude unit runs on ACP or wrapped with a gate-hook that provably ran, with no
  silent third option (#653)** — an org `allowManagedMcpServers` policy can no longer strip the
  hook and leave the unit ungoverned.
  **The worker fence covers every remote-write CLI it can name, and a provider read is refused
  rather than failing open (wicked-crew#663, #569, #671)** — eleven forge CLIs are denied whole in
  `src/remote_write_fence.rs`.
  **Workers get an OS write boundary by default: the repository boundary (#548)** — a real kernel
  mount in `src/worker_sandbox.rs` (Linux `bwrap`, macOS `sandbox-exec`); a host that cannot arm one
  fails closed unless the operator opts out.
  **A read-only unit cannot reach the project graph with raw SQL (#645, #642)**, in the absolute
  and the relative spelling both.
  **A human gate can amend the run's intent and the amendment reaches the evaluator (#555).**
  **A capture-learnings run that captures nothing says so, or the gate stops it (#535, BC-80)** —
  this is the change that forces the publish order: `PhaseDef` gained `requires_capture_report`
  and `PhaseDef` carries `#[serde(deny_unknown_fields)]`, so an engine older than this release
  refuses the whole workflow def the moment the key appears (#680). **core-ts must be on npm before
  wicked-crew is published.**
  Also in the cut: the DES-TEAMING-002 engine seams (the phase catalog and `plan::compose`, the
  plan approval gate, presets, the team supervisor on the bus, the worker-thread seam, reliable
  team publishing), the DES-MCP-TOOLS-001 engine seams (S1 one-evaluation judging, S3 the broker's
  output decision, S6 the non-recording policy preview), seat-instance identity (#591), the
  verify-floor platform matrix and its boundary-less opt-in (#416), deliverable-freshness (#640),
  approval-policy bench-and-fail-over (#670), and `Core.busEmit`/`Core.busRead` (#631).
  Platform note: the Windows leg of CI is the only flaky one (#589) and Windows is **not** a
  supported platform for governed runs.
- **A seat benched mid-run is never handed another unit of that run, and the bench is on the wire (`seatBenched`).** Since #590 S5 removed the per-phase ballots, nothing finds a dead seat before routing: a seat that looks signed in but cannot work (out of quota, say) is planned onto units, refuses the first one, and is benched for the run (`source: "worker"`) while that unit fails over. The later units planned on the same seat were still dispatched to it, one dead turn and one failover each: crew 0.7.45's release smoke (wicked-ci S04, run 36946090323) dispatched the quota-exhausted copilot for units 2 and 4. When the cursor advances onto a unit whose seat the run has benched, `advance_or_pause` now re-seats it first with the failover ladder's own rule (`next_failover_seat` over the eligible roster, restricted to the seats the unit's skills admit, judged on the template the unit will run, so a review never lands on the seat that built its work) and emits `unitReassigned`; a crash redrive that advances onto such a unit does the same. With no eligible seat left the run PAUSES on the unit at the dead-seat gate before anything is dispatched to the benched seat (the unit was never seated, so the prompt offers sign-in, reassign or reject). An operator's explicit reassign and a gate's approve-and-retry still dispatch where the operator said. New additive event `seatBenched {session, ord, cli, reason, source}`, emitted once per seat when a worker or judge refusal benches it, so a launcher can keep the seat out of its next launches. Tests: `a_seat_benched_mid_run_is_never_dispatched_again_and_its_later_unit_is_re_seated` (fails on the previous main: the dead seat is dispatched twice and no `seatBenched` frame is emitted) `with_no_live_seat_left_the_run_pauses_plainly_at_the_dead_seat_gate`, `a_later_unit_with_no_eligible_seat_left_pauses_instead_of_reaching_the_benched_seat` and the judge path's `a_judge_refusal_benches_the_seat_once_and_emits_seat_benched`.


- **A deliver strand never reaches the triage judge, and a judge can never re-run the deliver unit (ship re-proof N4).** With an operator present (`human_confirm` not `None`, i.e. every studio launch), a deliver failure carrying the `LIFT-CONFLICT` marker fell past the deterministic deliver-refusal arm into the attempt-0 LLM triage, whose `retry` re-dispatched the deliver unit: a second push with no gate (re-proof run, `stepFailed`/`failureTriaged` seq 364-376). A strand now skips every automatic remedy (trust-grant self-heal, triage, the retried-attempt gate) and takes the terminal path on every `human_confirm`, as it already did for `None`. Independently, `filter_triage_decision` turns any `retry`/`retry_with_flag` of a deliver unit into an escalation, so no future path into triage can re-open an ungated re-push.
- **The deliver gate states what will actually happen, and renders no raw separator (ship re-proof N3).** The prompt printed the deliver unit's description verbatim — the ` ||| ` segment marker included — and then promised "pushes branch … and opens a pull request on <repo>" unconditionally, so on a non-GitHub origin it said both "no pull request can be opened" and "opens a pull request". `deliver_gate_prompt` now leads with the phase's gate card (what the push does on this origin), states only what the engine knows (it commits and pushes the branch), makes the pull request conditional when there is no card, and folds the intent in as plain prose. Needs a core-ts release to reach crew.
- **A seat that cannot run a command because the HOST forces an approval policy is named and benched, not an opaque failure (core#670).** On a desktop whose enterprise-managed codex requirements forbid `approval_policy = Never`, headless `codex exec` falls back to `OnRequest`; there is no approver in exec mode, so the first command codex wants to run dies with `Rejected("approval request failed")`. The MCP S8 dogfood lost two runs that way: a codex evaluator unit failed before the garden shim ran, with that line and nothing else — no cause, no remedy, and the failover ladder re-tried the same seat. `SeatFailureReason::approval_unavailable` now classifies codex's own two refusals — each matched as a phrase PLUS the frame it arrives in (the tool router's wrapper, the app-server's process name), and on the transcript path over its TAIL only — so the existing bench-and-fail-over mechanism does the rest: the seat is benched for the run on FIRST occurrence (a signed, account-wide policy neither appears nor disappears mid-run, and a seat that already finished a unit is no counter-example — that unit simply never needed to run a command), the record says `codex (approval_unavailable — worker)` in `degradedReason`, and the unit fails over to a seat that CAN run. Two guards keep the repository's own prose out of it (review of PR #673, HIGH): the phrase alone is not a match without the launcher's frame, and a transcript is judged over its tail, because a launcher's refusal is terminal while the body of a long transcript is the unit's subject matter — the same reasoning the quota rule uses. A broader phrase (`approval`, `approval_policy`) would have misread a codex review of `plan_gate.rs` as a dead seat. The policy itself is outside wicked's reach; this is the disclosure and the route away from it, not a workaround. Tests: `a_forced_approval_policy_classifies_as_approval_unavailable` (which also pins five innocent sentences about approvals to `None` on both paths, and a transcript that QUOTED the launcher's whole line out of a file it was reviewing before failing for an unrelated reason — the seat is kept — against the same line TERMINAL, which classifies) and the `ApprovalUnavailable` arm in `a_transcript_refusal_benches_quota_only_while_the_seat_has_no_success` (both fail on the previous main).
- **A deliverable older than the run that declared it is not produced (core#640).** The engine's deliverable floor judged PRESENCE only, so a file a PRIOR run left behind passed it. Every crew interactive seam — chat, draft, demo — declares its write root keyed by DOCUMENT, not by run, so the same directory is handed to run after run: once one run wrote `draft.html` there, every later run on that document folded Ok having produced nothing at all. crew's floor caught this (`deliverable-floor.ts`, crew#320) and migration M9 deletes crew's, so the engine's had to catch it first. `path_policy::missing_deliverables` now takes the run's own launch clock — `event_log::run_started_ms`, the `ts` of the last `sessionStarted` record in the run's durable event log (one marker per launch; a resume or a redrive appends none, and a run id re-launched after its prior life went terminal is dated from the NEW launch, because the log deliberately outlives that life) — and reports a present-but-older file as `draft.html (stale: last written 3h before this run launched — a PRIOR run's artifact)`. A declared DIRECTORY needs one entry from this run, not all of them (appending a fragment beside a prior run's output is still producing). The floor is the run's FIRST-EVER event, so it is conservative by construction: output an earlier unit of the same run produced stays produced, across a resume or a redrive, and the 1 s slack matches crew's (two clocks, and a coarse filesystem truncates mtimes to the second). Zero-byte stays `(empty)` — the sharper statement. The launch clock is a three-state `LaunchClock`, not an `Option`: a run that records NOTHING (an embedder, a test) keeps the presence-only judgement, while a run that should have a durable trail and cannot be dated from it — the event log is best-effort, so an unwritable or truncated `<store>.events` sidecar — refuses its deliverables and says why, rather than failing open into the very defect on the one path that matters. A declared directory is walked depth-first with an early exit, because a run that overwrites `out/assets/report.html` in place changes no mtime above it and an immediate-children-only walk denied a phase that had done the work.
- **A launch on Windows no longer refuses its own extra write roots (core#640, second half).** The two launch call sites resolved the home from `$HOME` alone, so on native Windows — where `HOME` is normally unset and `USERPROFILE` is the home — the fail-closed "cannot locate the engine config tree" arm fired on every launch that declared `extra_write_roots` or `extra_read_roots`, which is exactly the set of runs (document, draft, demo) that declares them. `path_policy::launch_home` does the `HOME` → `USERPROFILE` two-step every other home lookup in the engine already does, and the refusal — still fail-closed when NEITHER resolves — now names both variables instead of sending the operator after the wrong knob.
- **The verify floor's platform matrix is written down, and a boundary-less host has an opt-in (core#416 items 1 and 3b).** The floor runs a repository's own check scripts only inside an OS write boundary, so on a host where none can be armed it denies every `repo_checks_floor` phase — `bug/verify`, `feature/test`, `migration/verify` and crew's served mirrors — on every run, regardless of the code. That is the right fail-closed choice; nobody had written down its consequence. **macOS is primary** (`sandbox-exec`, in the base system), **Linux is supported** (`bwrap` — install `bubblewrap`; without it the floor denies), and **Windows is not supported for governed runs**: there is no boundary the engine can arm there and none is designed (item 3, deferred). The matrix is now in the README, in `crates/wicked-governance/STEERING.md` and in the `repo_checks` module docs. For the operator who wants the checks anyway, `WICKED_REPO_CHECKS_UNSANDBOXED=1` runs them with NO write boundary and discloses it on every surface a reader can reach — `sandbox_level: "none"` on the report, on the recorded `FloorEnv`, on the `repoChecksEvaluated` event, in the floor's one-line summary and FIRST in the gate's own `floorNote`: the results are real, the pass is not containment evidence. It is per host, `1`/`true` only, never inferred and never a default; without it the denial now names both remedies instead of leaving the operator stuck. Surfacing the same fact BEFORE a run (item 2, on `/diagnostics` and the roster) stays open.
- **Every deny names its tool and its rule, and no record files a path as a tool name (core#570).** Run 35565185 produced 59 `governanceHookFired` records: its ONE deny read `{"decision":"deny","denyingPolicy":null,"toolName":"(unknown)"}`, so the single moment the fence acted was the single record that could say neither what was blocked nor which rule blocked it — and three allows named `/tmp`, a path, as the tool. Two root causes, both fixed where the record is written. (1) `append_boundary_deny` — the DEFAULT recorder for a blocked call, and the one that fired in that run — appended a bare claim (no tool-call annotation ⇒ `(unknown)`) with `policy_ids: vec![]` (⇒ `null`); the post-hoc write-root witness had the same annotation gap. Every engine recorder now annotates its own claim and names a rule in the `engine:` namespace the phase-scope fence already used: `engine:filesystem-boundary-write` / `-read`, `engine:governance-infra`, `engine:mcp-isolation`, `engine:remote-write-fence`, `engine:estate-command-fence` (the witness already carried `engine:write-root-witness`). The bare `append_decision` is now test-only, so no production path can reintroduce an unattributable deny, and an output-gate decision records `(output)` instead of degrading to `(unknown)`. (2) The tool name a record may carry now goes through one seam, `audit_tool_name`: a tool-shaped name (`Bash`, `mcp__estate__recall`, `str_replace_based_edit_tool`) rides verbatim, while a per-call DESCRIPTION — what ACP bridges put in `toolCall.title`, e.g. `/tmp` or `Reading /tmp/foo` — is filed LABELLED as `(described) …`. The raw string is kept (the record stays reconstructible) but nothing reads as a tool a policy could have matched.
- **The raw-SQLite fence also refuses the RELATIVE spelling of the project graph (core#645, second half).** The first pass needed the store SPELLED OUT — a pin variable (`$WICKED_ESTATE_DB`) or a path inside the engine-resolved graph dir — so `cd <graph-dir> && sqlite3 graph.db 'UPDATE nodes SET risk = 0'` walked straight through: the `cd` goes into an ADMITTED write root (SQLite has to create its `-wal`/`-shm` siblings there), so no boundary arm objects, and the sqlite segment then names neither a variable nor a path the literal scan can see. Reproduced against the merged binary in a throwaway home: the hook exited **0** and the statement zeroed the `risk` column the issue is about. A relative token in a sqlite-capable segment is now resolved against where the shell STANDS — the install fence's per-attempt cwd sidecar (so a `cd` in an EARLIER allowed call counts too) plus a left-to-right walk of this command's own moves. The walk is what makes it hold: an adversarial probe matrix against the first cut found three more spellings open — `pushd <graph-dir> && sqlite3 graph.db` (`pushd` moves the shell exactly as `cd` does, and the install fence already tracked both, so the write-escape arm of core#540 now sees it too), `cd "<graph-dir>"` (the quotes had to come off before the path was resolved) and `cd <graphs> && cd abc123` (a CHAIN — each move resolves against the one before it, not against the launch cwd) — through `path_policy`'s own normalize → symlink-resolve → containment chain, so `..`, a symlinked store and Windows spellings are judged exactly as the boundary judges them rather than by a second path notion that could disagree. Only PATH-SHAPED fragments are resolved (one carrying a `/` or a `.`): resolving every bare word would refuse `select` the moment the shell stood in the store dir, and a control that fires on legitimate work is how a control gets switched off. A sibling graph key (`…/graphs/abc1234`), the unit's own fixture db and the read-only estate transport stay allowed from inside the store dir. Test: `a_relative_spelling_of_the_project_graph_is_refused_too` (fails on the previous main). The disclosed literal-scan limit is unchanged: a renamed interpreter, or a path assembled from a shell variable (`D=$WICKED_ESTATE_DB; sqlite3 "$D" …`), still evades it — OS-level containment is the hermetic layer.
- **A read-only unit cannot reach the project graph with raw SQL (core#645, after core#642).** The graph dir is an admitted write root — SQLite has to create its `-wal`/`-shm` siblings — and the write-root witness deliberately skips it, because the read-only shim checkpoints it legitimately. So `sqlite3 "$WICKED_ESTATE_DB" 'CREATE TABLE …'` passed every check: the path gate saw an admitted root, and the estate allowlist never looked, because the program word is no estate binary. The graph feeds risk scoring, so the estate command fence now also refuses a sqlite-capable program (a `sqlite3`/`sqlite-utils`/`litecli` client, or a `python*`/`node`/`deno`/`bun`/`ruby`/`perl` interpreter hosting a driver) whose segment NAMES the store — by a store-pin variable (`$WICKED_ESTATE_DB`, `${WICKED_HOME}`, `os.environ["WICKED_MEMORY_DB"]`) or by a path inside the engine-resolved graph dir. The read-only estate transport stays allowed (it names the store on purpose), and a sqlite call on the unit's own fixture db is untouched. A chat gets the same fence: its graph is grounded read-only, so its key dir is deliberately not a write root, and the boundary now carries the store it is BOUND to (`BoundaryCtx::graph_store_db`) — reading the fence off the write dir alone left a chat able to name the graph by literal path. Same defense-in-depth limit as the rest of the scan: a renamed interpreter or a path assembled from a variable still evades a literal scan.
- **A human gate can AMEND THE RUN'S INTENT, and the amendment reaches the evaluator (core#555).** `request_changes` reaches the creator and `approve { amend }` reaches one unit's instruction; nothing amended the acceptance list an EVALUATOR is handed, which is the launch intent. So a mid-run descope was structurally impossible: on run `0d0a522a` the coordinator withdrew an item, the creator reverted the work on instruction, and the evaluator FAILED the tree in its own words — "no approved amendment descoping #621 is present in my context; I judge against the handed acceptance" — then PASSED the same tree on the next attempt. A retry was a coin-flip, not a route. New gate arm `amend_intent` (`POST /runs/:id/gate {approve: true, action: "amend_intent", amend: "<text>"}`, `confirmGate(..., "amend_intent")`, `HumanDecision::AmendIntent`): the text is appended to the description of EVERY unit at or after the cursor — prefixed `APPROVED INTENT AMENDMENT (overrides the corresponding launch-intent item; judge the amended acceptance, never the withdrawn one)` — recorded on the run (`AgentSession::intent_amendments`, each with its cursor `ord` and decided-at) and audited by a new `intentAmended` event, emitted after the units and the session are durable and before `Resumed`. Idempotent on the text; refused with empty text, at a `plan_approval` gate and at a team pause, each before the gate row resolves (the gate stays open and re-answerable). A run with no amendment is byte-identical on the wire.
- **A capture-learnings run that captures nothing SAYS SO, or the gate stops it (core#535, BC-80).** A capture run whose skill loaded but never ran produced 0 proposals and reported `completed` — a hole in the "nothing lost silently" invariant, because nothing in the fold could tell that apart from a repository with nothing worth capturing. New phase flag `requires_capture_report` and the transcript output-marker layer it engages (`validator::parse_capture_report`, beside `parse_evaluator_verdict`): the phase's output must carry `wicked-capture-report {"derived": N, "submitted": M, "failed": K}` (JSON, `key=value` and `key N` spellings all read; the LAST marker line decides; a line missing any count is not a report). A missing marker DENIES with the contract text, as do a failed submission and proposals derived but never submitted; an honest `0/0/0` PASSES — capturing nothing is legal, saying nothing is not. The denial rides the ordinary fold, so it reaches the human gate (`escalate_denied_unit` → `AwaitingHuman`) even on `gate: auto`, and the counts are persisted on the unit (`WorkUnit::capture_report`) so `GET /runs/:id` carries the evidence. Deliberately a marker layer and not a file `validator_pin`: a file validator forces `executes_code`, which would run the SURVEYED repo's typecheck/lint/test during an onboarding survey.

- **A council ballot, a copilot seat and a codex seat load no ambient MCP server either (core#660, after core#657).** Three carriers core#657 left open. (1) **Council ballots.** `wicked_council::dispatch` launched the claude seat's vote with the deny fence and `ENABLE_CLAUDEAI_MCP_SERVERS=false` but never with `--strict-mcp-config`, so a repository `.mcp.json`, a local-scope entry in the worker home or a claude.ai connector recorded on the seat's account still loaded for the vote — the sharpest of the residuals, because a council convenes on the operator's own signed-in claude home. Every claude ballot's `trust_flags` now carry the flag, unconditionally. (2) **copilot.** Every copilot launch (wrapped and its own `--acp` bridge) carries `--disable-builtin-mcps` — copilot ships a built-in `github-mcp-server`, ENABLED by default, which is a GitHub write path the remote-write fence never sees — plus `--disable-mcp-server <name>` for every server its config sources name (the seat's `mcp-config.json`, and the workspace's `.mcp.json` / `.github/mcp.json`). Measured on GitHub Copilot CLI 1.0.88 with a throwaway `COPILOT_HOME`: `copilot mcp list` reads `probe (local)` + `github-mcp-server (http)` before, and `probe (local, disabled)` + `github-mcp-server (http, disabled)` with the flags. (3) **codex.** Every wrapped codex launch carries `-c mcp_servers.<name>.enabled=false` for every server in its seat home's `config.toml`. Measured on codex-cli 0.154.0: `-c mcp_servers={}`, which core#660 proposed, does NOT work (the table merges and the ambient server still reads `enabled`), the per-server form reads `disabled`, and the override is parsed after the prompt token. A config the pin cannot read, cannot parse, or names a server codex's own `-c` cannot address (a quoted key replaces the table and codex then fails to load its own config) REFUSES the launch — fail closed, like the skills composition. The pin rides EVERY launch, operator-inherit hatch or not: under the hatch there is no engine-minted seat root, so it reads the CLI's own home (`$CODEX_HOME` / `$COPILOT_HOME`, else the default under the home directory) — that is where an ambient MCP server is most likely to be, and a home that cannot be resolved refuses the launch (review of PR #672, HIGH). Still open and disclosed in `core#660`: the codex-acp bridge is a different binary and takes no `-c`, and copilot's bare MCP tool titles are still not recognised at layer 2 (copilot is `acp_input_governance: false` — disclosed-ungoverned — and with the pin nothing ambient loads). Tests: `a_copilot_or_codex_seat_launch_pins_every_ambient_mcp_server_off`, `a_config_the_mcp_pin_cannot_read_or_address_refuses_the_launch`, `a_copilot_units_argv_pins_its_ambient_mcp_servers_off_660` (end to end through `run_unit`) and the ballot assertion in `convening_a_claude_ballot_writes_the_shared_fence_and_fences_the_state_home_on_argv` (all fail on the previous main).
- **A codex read-only unit is told that the repository's checks cannot run under its sandbox, and where their exit codes are (core#503, disclosure).** codex's `--sandbox read-only` — the lever a phase with `executes_code: false` gets on a codex seat — denies every filesystem write and all network, not only writes to the tree, so the repository's own runners cannot start: vitest exits 1 "EPERM writing Vite temporary config", cargo 101 "denied access to `target/debug/.cargo-build-lock`", `npm audit` "Registry DNS lookup failed". The measured damage was not the denial but what the worker did with it: it reported checks it could not run as FAILING checks ("derived 7 / submitted 7 / failed 5") and settled on a CONDITIONAL verdict for a tree the engine's floor had passed. The unit's prompt now states the limit, says not to let a check it could not run decide the verdict, and points at the engine's deterministic floor, whose exit codes for that tree are on the run record. **This is a disclosure, not the fix core#503 asks for**, which needs a decision the issue frames: codex's `workspace-write` admits the WORKSPACE — the tree under review — and the wrapped carrier has no per-call judge to hold it, so admitting a check's scratch that way would trade an evaluator's kernel-level tree-write denial for it; the alternative is running the checks through the engine's floor on request. core#503 stays open for that decision. Test: `the_sandboxed_checks_instruction_names_the_limit_the_floor_and_the_notes_root`, plus the end-to-end assertion in `governed_worker_argv_for_a_codex_binary_on_a_no_code_phase_is_read_only`.
- **The worker fence covers every remote-write CLI it can name, and a provider read is refused instead of failing open (wicked-crew#663, core#569, wicked-crew#648).** `remote_write_fence::judge_tokens` judged `git` and `gh` only, so on a desktop logged into Azure DevOps or GitLab a worker seat could run `az repos pr create`, `az boards work-item create` or `glab mr create` and open a pull request, merge request or work item the engine never saw — the F-7R2-012 defect, one provider over. Every CLI that talks to a hosted forge or another VCS's server (`FENCED_PROVIDER_CLIS`: `gh`, `glab`, `az`, `hub`, `tea`, `bb`, `hg`, `svn`, `bzr`, `p4`, `jj`) is now refused WHOLE on all three carriers — the claude Bash deny rules are one rule per PROGRAM rather than a verb catalogue, and the command filter refuses the CLI through every wrapper, shell, quoting and credential-variable spelling it already judged `git` through. A verb catalogue was the wrong shape: it cannot name a provider it was not taught, and it cannot prove an unrecognised verb (`az devops invoke --http-method POST`) is a read. **The `gh` reads go with them (core#569):** the command layer permitted `gh pr view` / `gh issue list` while the filesystem layer masked `.config/gh` and the spawn stripped the tokens, so a worker got `exit 4` and substituted an unauthenticated WebFetch that answered with a silently partial inventory a phase reported as success (wicked-crew#648: 9 issues/4 PRs against a ground truth of 10/9). A provider refusal now carries `PROVIDER_REMEDY`, which says the seat has no forge login, that delivery is the deliver phase's job, and that substituting WebFetch or a public-API read is not the answer — name what could not be read in the phase output instead. The path layers learned the same providers: `.azure`, `.config/glab-cli`, `.config/tea`, `.subversion` join the worker's denied directories and the OS sandbox's masked secret dirs, `.netrc`/`_netrc`, `.hgrc`, `.p4tickets`, `.p4passwd` and `.config/hub` join the denied credential FILES, and the seat spawn strips `AZURE_*`, `GITLAB_*`, `GLAB_*`, `GITEA_*`, `FORGEJO_*`, `BITBUCKET_*` and `SYSTEM_ACCESSTOKEN` (from the daemon's environment AND from anything an earlier layer planted on the command). Tests: `every_provider_fence_string_is_a_hit`, `a_provider_read_is_refused_with_the_no_credentials_remedy`, `a_provider_credential_variable_in_front_of_a_command_is_fenced`, `every_fenced_provider_credential_store_is_denied_by_path_and_masked_by_the_sandbox`, and the same `PROVIDER_FENCE_STRINGS` corpus iterated by the gate-hook and ACP-bridge carriers (all fail on the previous main).
- **The worker fence for the operator's own Claude config dir no longer depends on the daemon's environment (core#403).** The `Read|Edit(<operator config dir>/**)` rules came from the DAEMON's `CLAUDE_CONFIG_DIR`, so a daemon a service manager or an `env -i` rig started with a minimal environment silently dropped them: a NON-default config dir — the seed source for the skills baseline, with the operator's hooks, plugins, memory and transcripts — was fenced for nobody. `~/.config/claude` joins `~/.claude` as an unconditionally denied well-known home, and the operator can record any other directory in `~/.config/wicked-core/worker-denied-dirs` (one absolute or `~/`-rooted path per line, `#` comments allowed), which is read on every launch whatever the daemon inherited. It fails closed like the rest of the module: an unreadable file, or a line the fence cannot spell a rule for, refuses the launch naming the file, the line number and the entry; a missing file is not an error. Test: `the_config_dir_fence_holds_with_an_empty_daemon_environment` builds the fence with `claude_config_dir: None` — the empty daemon — and fails on the previous main.
- **The MCP policy preview judges a call for every role, seat and mode without recording it (DES-MCP-TOOLS-001 S6).** `mcp_gate::preview_mcp_calls` runs the same `evaluate` that `evaluate_mcp_call` runs, over synthetic unit cells (creator = full write posture, evaluator = read-only evaluator, recon = read-only neutral, with a seat, a run mode and an optional workflow phase id), and appends no claim. Crew's `POST /mcp/policies/preview` and studio's policy matrix read it, so what the matrix shows is what a worker would get. **core-ts**: `Core.previewMcpCalls(requestJson)`, over the Core's own store, opened read-only. Test: `the_preview_matrix_equals_evaluate_mcp_call_over_the_same_fixture_rules` compares every cell with a token-bound `evaluate_mcp_call` over the same fixture rules (it does not compile on the previous main).
- **A chat a run was launched from survives the idle reaper until that run is terminal (crew#619, engine half).** The reaper (`WICKED_CHAT_IDLE_SECS`, 30 min by default) counted only turns, so a chat whose promoted run executed for two hours was reclaimed mid-run and the operator lost the thread that launched it. New `Core::chat_hold(chat_id, run_id)` (core-ts `chatHold(chatId, runId)`, resolving `"true"`, or `"false"` for a chat not open on this engine) records the link. Each sweep asks the store which held runs are non-terminal (only when a chat is held) and passes those chats over; when the last holding run ends, the chat's idle clock restarts, so the operator gets a full TTL to come back. The pool cap evicts unheld chats before a held one, closing a chat drops its holds, a store that cannot answer keeps every hold, and `chatList` entries carry `heldBy`. The crew launch route still has to call `chatHold` for a launch carrying `chatId`; crew#619 stays open for that. Tests: `a_chat_held_by_a_live_run_survives_the_reaper_until_the_run_ends`, `the_pool_cap_evicts_unheld_chats_before_a_held_one`, `closing_a_chat_drops_its_holds` and `the_chat_reapers_liveness_oracle_reads_run_status_from_the_store`.
- **A seat no longer inherits the daemon's own `WICKED_GARDEN_ROOT` (core#588, core#598).** The launcher sets the variable per spawn from the run's pinned skills generation, and only when it delivers one. A daemon started from a shell with the Claude Code garden plugin loaded exports its own value (the operator's live checkout), and a seat nothing was delivered to inherited it, so it ran unpinned skills. That was also why `a_separate_pi_bridge_is_handed_the_skill_dirs_and_launcher_env_not_flags` failed on every plugin-enabled developer machine. The reading is settled as a leak, not a test artefact: `WICKED_GARDEN_ROOT` joins `ENGINE_INTERNAL_ENV`, so `hardened()` strips it on every child and the launcher sets it after. The test now pins a decoy ambient value itself and fails on the previous main.
- **A seat instance suffix is lowercase only (core#597).** `claude#A` and `claude#a` named `claude-A` and `claude-a`, one directory on APFS and on NTFS by default, so two roster seats shared a configuration home. The suffix is now `[a-z0-9_]+` and an uppercase letter is refused, not folded (folding would make the collision universal). Tests: `an_instance_suffix_with_an_uppercase_letter_is_refused_not_folded` and the `claude#A` case in `an_unacceptable_instance_suffix_is_refused_not_sanitized` (both fail on the previous main).
- **The broker's output decision for a brokered MCP call (DES-MCP-TOOLS-001 S3).** After an upstream answers and crew's broker has scrubbed the result, `evaluate_mcp_output` runs the same `select_any` + `decide` the call went through, over the same context with `args` replaced by `raw` (the scrubbed result text; the call-time gate already judged the args), so an output policy is one more steering rule (`applies_to: [mcp:<server>]`, `trigger.contains` over the result, `effect: deny`). A deny withholds the result and is recorded as an advisory `mcp-deny:` claim naming the denying rules; an allow records nothing (the call's own allow is already in the decisions log); a deny that cannot be recorded is refused (`guard_error`). **core-ts**: `Core.evaluateMcpOutput(requestJson)`.
- **Every brokered MCP call is judged, recorded and disclosed by one engine evaluation (DES-MCP-TOOLS-001 S1).** `mcp_gate::evaluate_mcp_call` judges a call crew's MCP broker received from a worker, for the unit its capability token is bound to: an unregistered tool is denied (`engine:mcp-unregistered`), a write or destructive tool in a read-only or evaluator unit is denied on every seat and in every mode (`engine:mcp-phase-role`), then `select_any` + `decide` run over the unit's phase tokens plus `mcp`, `mcp:<server>`, `mcp:<server>/<tool>` and `mcp-mode:<ask|balanced|autonomous>`, deny dominating. The first use of a server asks in every mode (`engine:mcp-first-use`; the approvals ledger is the `MCP-FIRST-USE` rule's `excludes`), and after approval the run's mode decides (`human_confirm` all = ask, before:N = balanced, none = autonomous). The posture ships as the `governance/packs/mcp-defaults` pack, seeded insert-only at boot, with recall-only twins for the engine gates. A tool with no annotations is class `write`. A denied call is recorded as the advisory claim class `mcp-deny:` and disclosed as `workerToolCallDenied` (carrier `shim`), and the unit continues; an ask is `allow_with_conditions` with `mcp:approval` and never resolves the phase gate; a call that cannot be recorded is refused (`guard_error`). Both carriers hand a governed worker `WICKED_MCP_TOKEN` and `WICKED_CREW_URL` when the daemon has `WICKED_CREW_URL` set: the wrapped carrier binds the token for the unit's process, the ACP carrier mints one per process and binds it per turn. **core-ts**: `Core.evaluateMcpCall(requestJson)` and `Core.mcpToolClass(annotationsJson, classOverride)`.
- **Governed workers load no ambient MCP server, and every MCP call is denied (core#657).** A governed claude or opencode worker could load MCP servers the engine never handed it: a repository `.mcp.json`, local-scope entries in the worker home, claude.ai connectors, or the opencode worker-home, `~/.opencode` or project config. Their calls reached the ACP bridge as `kind: "other"`, which is not write-class, so they were allowed even in a read-only evaluator phase. Wrapped claude now runs with `--strict-mcp-config` (a template stating `--mcp-config`/`--strict-mcp-config` is refused), every ACP `session/new` pins `strictMcpConfig: true`, every seat spawn sets `ENABLE_CLAUDEAI_MCP_SERVERS=false`, and opencode's inline config denies and hides every `<server>_<tool>` (`"*_*": "deny"`, restated on the pinned `build` agent). An MCP call that arrives anyway (`mcp__*`, or opencode's `<server>_<tool>` title on an opencode seat) is write-class and unregistered. It is refused on every posture on both carriers and recorded as an advisory `mcp-deny:` claim, plus `workerToolCallDenied` on a fenced ACP unit.
- **A launch-refusal gate no longer tells the operator to reassign the unit (studio#315).** The two refusal prompts (`Unit N (cli) refused its environment on attempt K` and `Unit N failed again on attempt K before its work was judged`) ended "or reassign the unit to a different CLI first", a lever the studio gate card hides on these gates because another seat meets the same environment (run `db708484` lost its route that way). They now read "Fix the cause, then approve to retry (optionally amend), or reject to stop the run. Another CLI meets the same environment, so reassigning does not fix a refusal." The triage-escalation prompt keeps its reassign clause: that failure is the seat's. Tests: `two_consecutive_environment_refusals_open_two_gates` and `an_unclassified_refusal_on_a_retried_attempt_gates` assert the new wording (both fail on the previous main).
- **The state-home registry classifies `mcp`, crew's MCP tools registry directory.** Crew's MCP tools slice (DES-MCP-TOOLS-001 S2) stores its registry at `<state home>/mcp/registry.json`: upstream servers, their tools and secret references (never secret values). An entry the registry does not classify refuses every worker launch (core#411), so the entry lands in core first. It is a crew-owned dir with `worker_read: none`, so the worker Read fence denies it like every other crew store. Test: `the_embedded_registry_is_well_formed_and_classifies_every_known_store` asserts `mcp` is classified (fails on the previous main).
- **The check floor tells a flake, a host limit and a masked regression from a real regression, and an unconfigured repo no longer pays for three full suites (core#553, core#481, core#546, core#482).** (1) core#481: libtest failure ids are now qualified by their test binary, read off cargo's per-binary `to rerun pass` line (`test t::shared [-p b --lib]`), so the same test name red in crate A on the base no longer masks a regression in crate B; the auto-detected `cargo test` runs `--no-fail-fast` so a red crate cannot hide the crates after it; and identical failure sets are classed `pre_existing_in_sandbox` (the fact the comparison shows), with `floor_env_mismatch` no longer produced. (2) core#546: a failing test whose captured output carries a nested-sandbox launcher signature (`sandbox-exec: sandbox_apply: Operation not permitted`, bwrap namespace refusals) on both trees is `env_cannot_run`. It does not deny, and `gateEvaluated.floorNote` says "the floor could not run N tests on this host … external CI is the test gate for them". A head-only failure with the signature still denies, and the note names the likely cause. (3) core#553: a head-only set of at most 2 libtest ids is re-run once, each alone (`cargo test … -p <crate> --lib -- --exact <name>`). When each one passes, and libtest printed it as `ok`, the check is `flaky_under_load` and does not deny. Both attempts are on the record (`checks[].reruns`, each with its own `boundNote` load). Otherwise it stays a `regression`. (4) core#482: a repo with no configured test command gets a derived targeted set at the creator floor: `cargo test -p <crates owning the touched files>`, or `vitest related --run --passWithNoTests <files>` for a plain `vitest` test script. It falls back to the full set when a manifest, lockfile or config is touched. The verify floor keeps the full suite. Wire (additive): `checks[].envCannotRun`, `checks[].reruns`, classifications `env_cannot_run` and `flaky_under_load`. Tests: `libtest_ids_are_qualified_by_their_binary_481`, `a_same_named_failure_in_another_crate_is_a_regression_481`, `a_launcher_signature_failure_is_env_cannot_run_546`, `an_isolated_rerun_narrows_cargo_test_to_the_one_id_553`, `a_single_head_only_flake_is_rerun_alone_and_classed_flaky_553` and `an_unconfigured_repo_derives_its_targeted_set_from_the_touched_files_482` (all fail on the previous main); `baseline_diff_denies_only_regressions` is updated for the qualified ids and the derived set.
- **A governed claude unit runs on ACP or wrapped with a gate-hook that provably ran; there is no silent third option (core#653).** An org `allowManagedHooksOnly: true` makes Claude Code drop every `--settings` hook, so the wrapped carrier's PreToolUse gate-hook never fired, and the input fold read an armed marker with no claims as "made no tool calls". Such a unit passed as governed with every tool call unchecked. Two layers now fail it closed. (1) At spawn, the wrapped carrier reads the claude worker home's `remote-settings.json` and the system `managed-settings.json` (plus `managed-settings.d/*.json`). When `allowManagedHooksOnly` is true it refuses the governed unit with the escalation "claude can't be governed on the wrapped path on this machine: org settings allow only managed hooks …; ACP is unavailable" and never spawns claude. A claude seat with an admitted ACP bridge keeps running on the ACP carrier, which uses no hook. The wrapped carrier only sees such a unit when ACP is unavailable (no `[cli.acp]`, a missing bridge, a dead session). (2) In the fold, a unit armed on the wrapped carrier that reported tool calls (`StepOutput.tools`, the `ToolInvoked` list) but left no hook-fired sentinel for its phase is denied `governance_unproven`. A unit that made no tool calls still passes. This covers any managed source the spawn check does not read, such as MDM profiles. Tests: `a_wrapped_unit_with_tool_calls_and_no_hook_proof_is_governance_unproven`, `a_governed_wrapped_unit_with_tool_calls_and_a_silent_hook_is_denied_unproven`, `a_governed_claude_unit_is_refused_on_the_wrapped_carrier_under_managed_hooks_only` and `managed_hooks_only_with_acp_unavailable_refuses_the_governed_claude_unit` (all fail on the previous main); `managed_hooks_only_with_acp_available_runs_the_governed_claude_unit_on_acp`.
- **Workers get an OS write boundary by default: the repository boundary (core#548).** A unit in a run worktree could write anywhere its user could — a Creator's `python3 -c "open('<sibling worktree>/x','w')"` and the F-E2E-029(b) install evasions (`env -C`, `npm_config_prefix`, a piped `sh -c`, an in-command symlink) reached sibling worktrees and the clone root, because the only guard read command text (PR #542's re-scope) and every built-in seat has `os_sandbox: false`. New `src/worker_sandbox.rs` arms a kernel mount on the worker process tree at spawn on BOTH carriers (the wrapped CLI spawn and the ACP bridge spawn): the clone root (its working tree, `.git`, every sibling under `wicked-worktrees/`) and the worktree's parent are read-only; the unit's own worktree, its gitdir (`.git/worktrees/<name>`) and the shared `objects`/`refs`/`logs` a commit on the run branch writes are given back. Everything outside the clone is unchanged — the seat's config home, package caches and the network — so a normal build, install or commit in the worktree behaves as before. macOS arms it with `sandbox-exec` (`EPERM`), Linux with `bwrap` (`--bind / /` + `--ro-bind`, `EROFS`). Not wrapped: a seat whose CLI arms its own OS sandbox (codex / codex-acp — a nested `sandbox_apply` fails on macOS, and codex's `workspace-write` is stricter), a cwd that is not a linked worktree (chat scratch, repo-less runs), Windows, and a host whose launcher cannot arm (probed once per process: a daemon already inside a sandbox, a kernel refusing unprivileged user namespaces). A seat with `os_sandbox = true` keeps the strict allowlist profile. The command-text fences stay as defence in depth. Tests: `a_creator_cannot_write_a_sibling_worktree_or_the_clone_root_548` (sibling and clone-root writes fail with EPERM/EROFS; own tree, a commit on the run branch and a write outside the clone succeed) and `acp_spawn_in_a_run_worktree_cannot_write_a_sibling_by_default_548` (fails on the previous main: exit 0, file written). Follow-up: the `sandboxPosture` disclosure (`pipeline.rs`) still reads `advisory` for these seats until it learns the default boundary.
- **A nested-worktree floor regression test for the Linux jail (core#460).** `the_floor_passes_and_writes_its_report_in_a_nested_worktree_460` runs a floor script inside the validator jail against a run worktree whose `.git` is a file pointing at `<clone>/.git/worktrees/<name>` (outside the rw-bound run dir), with the clone under the system temp dir, and asserts the floor sees the change, writes its report in the tree and passes — on the ubuntu CI leg under `bwrap`, on macOS under `sandbox-exec`. The fix itself shipped in #505 (core-ts 0.7.27: no `--tmpfs` over the system temp dir); reproduced in an Ubuntu container with bubblewrap, the pre-#505 argv fails with `fatal: not a git repository: <clone>/.git/worktrees/run1` and the current one passes. wicked-smoke S04 on ubuntu reaches deliver with core-ts 0.7.30 (wicked-ci run 36067791652).
- **A rework that changes nothing no longer admits a floor-failed tree (core#544).** A `request_changes` or approve-retry re-dispatch re-baselines the creator's tree, and the default floor keyed on "did THIS attempt change the tree" — so an attempt that edited nothing read `tree_changed: false`, ran no checks, dropped the checks clause from `criterion` and reported `deterministicPass: true` for the tree the floor had just failed. Every floor report now records the tree it ran ON (`RepoChecksReport.tree`). An attempt that leaves the tree identical to the one the unit's last floor judged carries that verdict forward: a failed one denies again with its own source (`repo_checks` / `repo_checks_timeout`), the checks clause stays in `criterion`, and `gateEvaluated.floorNote` says "the rework made no change to the tree; this unit's last floor result on this tree stands (failed)". A tree no floor of the unit has judged (an operator's hand edit between attempts) re-runs the checks even when the attempt changed nothing; a rework that changes the tree re-runs them as before. Tests: `tests/floor_gate_actions.rs` (request-changes and approve-retry with no change, a repairing rework).
- **A launch refusal gates on every attempt, never `sessionFailed` (core#556).** The environment-refusal arm and the unrecognised-failure arm of the step-failure reducer ran only on attempt 0, so a unit whose retry refused again — after the operator took the gate's own reassign-and-retry — went straight to `sessionFailed` with no route back. The attempt counter now bounds only the automatic remedies (the trust-grant self-heal and the triage judge run on attempt 0 alone); the human gate opens on every attempt, its prompt names the cause and the attempt number, and an environment-refused unit is marked `Rejected` so the approved retry runs at a fresh attempt. Autonomous runs (`human_confirm: none`) keep the fail contract. Tests: `tests/launch_refusal_gate.rs`.
- **A floor that did not finish gets its own gate actions: `extend`, `targeted`, `accept_partial` (core#469).** At the escalation gate of a `repo_checks_timeout` denial, `POST /gate` can now answer `action: "extend"` (every check re-runs under 2× its bound), `"targeted"` (the repo's declared `test_targeted` replaces the full test set and `e2e` does not run; with no targeted command the test set is waived) or `"accept_partial"` (the checks that did not finish, and those that never ran after them, are waived; the rest re-run). Each re-runs the floor on the tree as it stands — the seat does not run again; its reviewed transcript is handed back to the fold — and the result goes through the ordinary gate, so a failing re-run denies again. Waived checks are disclosed in `gateEvaluated.floorNote`. New `HumanDecision::FloorRerun(FloorRerunMode)` (parsed by `HumanDecision::escalation_action`), refused at every other gate with the gate left open. core-ts `confirmGate` accepts the tokens with `approve: true` and no amend.
- **The evaluator's discarded edit can be adopted at its gate: `accept_suggestion` (core#467 item 4).** When the worktree guard restored the creator's tree and pinned the evaluator's edit (`suggestion_ref`), `action: "accept_suggestion"` applies the pinned tree to the worktree (`git read-tree --reset -u` through the pinned git dir, proven by a fresh snapshot) and rewinds to the creator as `request_changes` does (`unitReworkAmended.scope: "accept_suggestion"`); the creator then owns the change, and its floor judges the adopted tree. New `HumanDecision::AcceptSuggestion`; refused where no restored, pinned suggestion exists. The automatic bounded retry of a failed creator floor (#467's first residual) is split out as core#651.

- **A build unit is never routed to a seat that does not enforce input governance while one that does is eligible (crew#477).** Distribution picked each seated unit's first candidate in roster order, so a governed `build` unit could land on pi (`acp_input_governance=false`) and run the whole test suite with its tool calls unchecked. `distribute.rs` now puts the seats that enforce governance (`seat_governs`: an admitted ACP adapter, or a wrapped claude seat with the gate-hook) first for a build unit, including a team run's member steps. When no eligible seat that enforces governance admits the unit, it is still routed and `degradedReason` names the unit and the ungoverned seat. Review and test units are unchanged.
- **A creator step may change its own tree: the catalog `produce` step's documents are kept (D14).** `produce` is role creator with `executes_code: false`, and `plan_from_def` set `worktree_guarded = !executes_code && !tool`, so the worktree guard treated it like a reviewer and DISCARDED the documents it wrote into the worktree (dogfood run 1a22f803: `docs/design/…/spec.md` + `prototype.html`). The marker is now `!executes_code && !tool && role != Creator` (`src/plan.rs`): only non-creator read-only steps (understand, review, critique, …) are guarded, and an unguarded creator gets the ordinary write posture on both carriers (`write_posture::WritePosture::of`). `executes_code` still alone decides the repo-checks floor and the evidence pin; evaluator ≠ creator holds because the later review and critique steps run on distinct seats. A unit persisted with the old marker keeps the old guard and `DeliverableRoots` posture. Tests: `plan::tests::a_non_code_creator_step_is_not_worktree_guarded_and_the_read_only_steps_are`, `evaluator_worktree_guard::{a_produce_step_that_writes_docs_into_the_tree_keeps_them, a_read_only_understand_step_that_changes_the_tree_is_still_discarded}`.
- **A docs-only design scope no longer fails closed on a stale graph (X1, D9).** `review_scale::classify` read `.html` as code, so a PA scope of `docs/design/…/spec.md` + `docs/design/…/prototype.html` was behavioural, read a graph indexed at another commit, scored 100 and took the full floor (test_plan, architecture, security_review) for a design doc. HTML/HTM/SVG under a `docs`/`doc` directory, and raster images (png, jpg, jpeg, gif, webp) anywhere, now classify as docs (extensions matched case-insensitively), so the scope scores 0 and the graph is not read. HTML and SVG elsewhere (`index.html`, `public/logo.svg`) are still code, and a behavioural file on a stale graph still fails closed at 100.
- **The write-root witness no longer watches the engine's code-graph store (issue #541 follow-up).** A read-only unit's witness roots (`compute_witness_roots`: write set minus notes root) included the repo-graph key dir, which is in the write set only so SQLite can create its `-wal`/`-shm` files. Estate's `--readonly` MCP still opens that store read-write and checkpoints on close, and the daemon's indexer refreshes it, so a `pa-scope` unit that grounded on the graph through the estate shim was DENIED by `engine:write-root-witness` naming `<state home>/repo-graphs/<key>/estate.db`. The witness now drops EXACTLY the graph dir the engine computed (`execute_wrapped::graph_write_dir`): the ACP carrier carries it as `BoundaryCtx::graph_write_dir`, the wrapped launcher arms it as `WICKED_GRAPH_WRITE_DIR` (new, in `ENGINE_INTERNAL_ENV` so no unrelated child inherits it). A root that only looks like a graph dir (`/tmp/repo-graphs/app`) stays witnessed. The worktree and declared extra roots are still witnessed: a read-only unit writing a file in its worktree is still denied.
- **A launch re-indexes a stale repo graph at the run's base before the run is scored (D8).** A launch fetches and starts from the remote tip (`repo::create_worktree_based`), but the repo graph stayed at the commit onboarding indexed, so `graph_age` read it as stale and every behavioural plan or PA scope failed closed at 100 and paid the full floor. On the launch's worktree thread (off the actor), `code_graph::index_at_base` now runs `wicked-estate index <worktree> --db <repo graph>` when the repo has a graph that is not at the base (incremental: only changed files are re-extracted), bounded at 120 s and serialized per process. A current graph is left alone; a never-indexed repo stays onboarding's job; a failed or timed-out index is logged and the score fails closed as before. The graph's `indexed_root` then names the run's worktree.
- **A plan or preset step's declared deliverables must carry content (DES-TEAMING-002 X3).** The engine's deliverable floor (`path_policy::missing_deliverables`, enforced for every unit at the one fold every runner posts into) now counts a ZERO-BYTE file or an EMPTY directory as missing, reported as `<path> (empty)`, and a relative deliverable that is a symlink resolving outside the base it was found in (the absolute branch's containment rule), the rule crew's appended `verify-deliverables` phase already enforces (`packages/crew/src/core/deliverable-floor.ts`). A catalog step's `required_deliverables` (grow-only, §8.3) already flowed plan step → composed phase → unit → floor; a new end-to-end test pins it through a repo-less preset launch with a declared write root (the interactive shape M9 migrates): missing and empty are Rejected (`deliverables`) and pause at the escalation gate, a written document passes.
- **Migration wave 1: `chat` and `onboarding` are built-in presets; four unlaunched workflows are deleted (DES-TEAMING-002 §14 M3, M4, M5 + collab).** `builtin_presets()` (`src/catalog.rs`) now seeds `chat` (explore → `understand`) and `onboarding` (index → annotate, two `run` Tool steps carrying the `{repo_root}` / `{code_graph_db}` placeholders), each the consumer's §11.2 mapping, so `LaunchSpec.workflow: "chat"` / `"onboarding"` keeps launching under the same name, now as a team plan (`team_plan.preset`, per-run def `<run>:plan-1`). Neither is a creator plan (no `build` / `produce`), so X1 adds no `pa-scope` step: the plan is decided at launch with score 0, an empty floor and no pause; neither has an evaluator step, so evaluator ≠ creator routes nothing and `onboarding` still launches with `clis: []`. **Deleted:** `onboarding_def()` and `collab_def()` (and their `WorkflowRegistry::with_defaults()` seeding, which is now `feature` / `bug` / `migration`), and `workflows/{chat,survey-repo,memories,domain-graph-slice}.json` (operator decision 2026-09-26: nothing in crew or studio launched `survey-repo`, `memories`, `domain-graph-slice` or `collab`, so they get no preset). A launch naming one of those four ids is now refused `unknown workflow`. The C1 fixture keeps pinning the two migrated presets from `tests/fixtures/catalog/migrated-defs.json`; the four deleted consumers leave `mappings.json` (§11.2's bold cells go from eleven to nine). The pinned exempt / ungated evaluator lists (`collab/critique`, `collab/verdict`, `domain-graph-slice/validate`) are now empty.

- **`Core.busEmit` + `Core.busRead`: crew writes and reads the bus through the engine (wicked-core#631).** The engine is the one writer and the one SQLite library on its bus, so crew can drop its in-daemon better-sqlite3 and its child-process writer (crew#679/#680). **`Core::bus_emit(event_json)`** (core-ts `busEmit(eventJson): Promise<number>`) takes an event as wicked-bus `emit()` takes it — `{event_type, domain, subdomain?, payload, idempotency_key?, producer_id?, ttl_hours?}` — validates it as wicked-bus `validateEvent` does (`WB-001 …`: the `wicked.<seg>(.<seg>)*` type in at most 128 chars, domain/subdomain at most 64, an object payload within `config.max_payload_bytes`; a field this emit does not write is refused, not dropped) and writes it through `BusDb::emit`: the same row and two-timer TTL, and a key already on the bus resolves to the existing row's id (wicked-bus raises WB-002 there, which crew treats as success). It is not wicked-bus `emit()` in full: no schema registry (size policy, CAS offload, JSON Schema) runs, and no causality field (`correlation_id`, `session_id`, `parent_event_id`) is taken from the environment. **`Core::bus_read(after_id, limit, type_prefix?, include_expired?)`** (core-ts `busRead(afterId, limit, typePrefix?, includeExpired?): Promise<string>`) answers `{next, rows}`: live rows (`expires_at` in the future; every row with `include_expired`, for history readers) after the cursor, oldest first, filtered by a literal type prefix in SQL, at most `limit` (capped at 1000), each a whole `events` row with `payload` parsed; `next` is the last row's id on a full page, else the bus tail read before the rows (so a short page never rescans what the prefix skipped), and `0` when the cursor is past the tail (the file was replaced and its ids restarted); `limit` 0 answers the tail alone. Both run on the caller's thread (the libuv pool from JS) over the process-wide `BusDb::shared` connection, never through the actor, and error when the core has no bus. `BusEmit` gains `producer_id`, and opening a bus adds wicked-bus migration 3's seven `events` columns (`parent_event_id`, `session_id`, `correlation_id`, `producer_id`, `origin_node_id`, `registry_schema_version`, `payload_cas_sha`), each only if missing and in that migration's order, so an engine-created file has a wicked-bus-created file's column order (wicked-bus's archive sweep copies rows by position); a `duplicate column name` from a racing JS migrator is success.
- **The PA scopes a plan that declares no scope (DES-TEAMING-002 rev 13, seam X1).** A launch plan with a creator step (`build` / `produce`) and no declared `touch` — every preset, and a user plan that left `touch` out — is no longer scored 100 at launch (`"no declared scope"`), which put every preset launch, the default `feature` one included, in the top band with a `plan_approval` pause even in auto mode. Its plan rev 1 is now one READ-ONLY step, `pa-scope` (catalog `understand`, the PA seat), accepted by the engine without the matrix and never paused by the run-level policy. The PA ends its answer with one line (`plan_gate::scope`, parsed like `PLAN+`): `SCOPE {"touch":[…]}` on a repo — scored by the same scorer and blast-radius rules as a declared touch (no usable graph ⇒ 100) — or `RISK {"score":N,"reasons":[…]}` with no repo, which raises the lowest-band baseline (`THRESHOLDS.repo_less_baseline` = 0) through `path.scored.model.add` and can never lower it. At the scope step's boundary (`team_gate::apply_scope`, ahead of T4's revision hook) the scope step plus the launch plan go through `plan_gate::decide` as the INITIAL plan (`plan.proposed{by:<PA>, kind:"initial"}` → `path.scored` → floor fill → the matrix → `plan.accepted` or a `plan_approval` gate), before any creator step dispatches. A missing or malformed answer fails closed at 100 with the reason `"the PA declared no scope"`; a scoped plan that is refused or cannot be planned fails the run. `Core.previewPlan` of such a plan answers `graph: "pending_pa_scope"` (the baseline floor, the `pa-scope` step first, a "pending the PA's scope" reason) instead of 100 as if final. A floor override now needs a declared `touch` (refused at launch otherwise); a mid-run `propose_plan` while the PA is scoping is refused. T4's diff re-score still ratchets from the scoped band.
- **The PA scopes a plan that declares no scope (DES-TEAMING-002 rev 13, seam X1).** A launch plan with a creator step (`build` / `produce`) and no declared `touch` — every preset, and a user plan that left `touch` out — is no longer scored 100 at launch (`"no declared scope"`), which put every preset launch, the default `feature` one included, in the top band with a `plan_approval` pause even in auto mode. Its plan rev 1 is now one READ-ONLY step, `pa-scope` (catalog `understand`, the PA seat), accepted by the engine without the matrix and never paused by the run-level policy. The PA ends its answer with one line (`plan_gate::scope`, parsed like `PLAN+`): `SCOPE {"touch":[…]}` on a repo — scored by the same scorer and blast-radius rules as a declared touch (no usable graph ⇒ 100) — or `RISK {"score":N,"reasons":[…]}` with no repo, which raises the lowest-band baseline (`THRESHOLDS.repo_less_baseline` = 0) through `path.scored.model.add` and can never lower it. At the scope step's boundary (`team_gate::apply_scope`, ahead of T4's revision hook) the scope step plus the launch plan go through `plan_gate::decide` as the INITIAL plan (`plan.proposed{by:<PA>, kind:"initial"}` → `path.scored` → floor fill → the matrix → `plan.accepted` or a `plan_approval` gate), before any creator step dispatches. A missing or malformed answer fails closed at 100 with the reason `"the PA declared no scope"`; a scoped plan that is refused or cannot be planned fails the run. `Core.previewPlan` of such a plan answers `graph: "pending_pa_scope"` (the baseline floor, the `pa-scope` step first, a "pending the PA's scope" reason) instead of 100 as if final. A floor override now needs a declared `touch` (refused at launch otherwise); a mid-run `propose_plan` while the PA is scoping is refused. T4's diff re-score still ratchets from the scoped band. On an UN-TEAMED repo run (no bus: the supervisor never re-scores its diffs) a declared scope could never be corrected, so its `SCOPE` fails closed at 100 (`"no diff re-score on an un-teamed run"`). Only the PA seat's answer counts (another seat's is not recorded, so it fails closed). A restart between the scope step's fold and its boundary's write never finalizes the run: the exec-mode re-drive routes it through `advance_or_pause`, and `finalize_run` refuses a run whose plan is still held. **Ord shift:** the `pa-scope` step is ord 1, so the preset's own steps start at ord 2 and a `human_confirm: before:<n>` names a unit one later than before X1. Follow-up for studio: its composer sends `before:N` in its own step numbering (`wicked-studio src/components/ChatInput.tsx:583`), which now lands one unit early on a scoped launch; and `previewPlan`'s `pending_pa_scope` floor is the baseline's, not the run's, so it must not be drawn as the real floor.

- **A scoped launch refuses an authored step named `pa-scope` (wicked-core#635).** The id is reserved for the PA's scope step (X1). `Core::launch_run` already refused it through its authored-def check; the campaign launch path (`launch_run_inner` → `team_plan_at_launch`) did not, so the scope rev registered and the collision surfaced only at the scope step's boundary. `plan_gate::scope_rev` now refuses it before anything registers or persists, naming the id.
- **`Core.catalog()` serves each entry's `verified_evidence`.** `CatalogEntry.verified_evidence` is the entry's `PhaseDef::verified_evidence` (`true` for `test` and `domain_coverage` today): a step of such an entry is an acceptance requirement of the run that contains it. With this, crew can declare a plan or preset run's acceptance from the steps the run contains instead of a registered def looked up by name (crew#683). Additive key.

- **The T8 engine bindings: the catalog, a plan preview, a mid-run plan edit (DES-TEAMING-002 T8 (c), (e)).** Three commands crew's team routes call (they answered 501 until now). **`Core.catalog()`** (`catalog_entries()`, `src/catalog.rs`): the thirteen entries in catalog order as `{id, kind, role, gate, gate_type, executes_code, executor, validator_pin, pinned, evidence_floor, skill_ref, description}`. **`Core.previewPlan(planJson, projectId?, humanConfirm?, repoRef?, deliverStepJson?)`** (`Core::preview_plan`, `src/plan_gate/preview.rs`): what the launch would compute, nothing persisted or published — the plan as the launch resolves it, its `precheck`, the intent score against `repoRef`'s code graph at the base a launch would start from (`repo::local_run_base`: the local remote-default tip, else HEAD — read without a fetch, and only for a behavioural touch set), `decide` over a fresh plan state carrying the launch's deliver step, and `check_def_plans` on the def (a plan the launch would refuse is the preview's error). JSON `{score, deterministic, reasons, destructive, band, high_risk, floor, floor_override, steps, def, pauses, pause_reason, graph}`; the floor-fill fields are `plan::FloorFilled`'s (`decide` now returns the fill it decided on); `graph` is `ready` | `not_needed` | `unavailable`. **`Core.proposePlan(runId, planJson, requestId)`** (`Core::propose_plan`, `Command::ProposePlan`): the steps to add are validated by a dry run of `revise` (compose, provenance, a step the plan already has), refused once the deliver step has started, then held on the plan state (`TeamPlanState.edits`) and applied at the next step boundary by T4's `apply_held_revision` — FIRST, before a held floor raise or the PA's `PLAN+` lines, which the approval matrix then judges against the human's rev. Like an edit at the gate, the human's edit is approved by its author (`plan.accepted{by:"human"}`, no `plan_approval` gate of its own); floor fill and the ratchet still apply. The engine publishes `plan.proposed{by:"human", kind:"edit"}` sourced by the request id; the answer is `{proposal_id, duplicate, band, high_risk, floor_added}` (what the edit does to the run, from its dry run); a spent request id (`TeamPlanState.edit_requests`) answers `duplicate: true` whatever the run's state; an edit is refused while a plan awaits approval (edit it at the gate); an edit taken but not applied (the deliver step ran, the revision could not be planned, the run ended first) publishes `plan.refused`.

- **The team supervisor on the bus, member steps, councils (DES-TEAMING-002 seam T6).** The monitors' host moves off the engine's event fan-out onto a bus cursor (`src/team/supervisor.rs`): at spawn it snapshots the bus tail, arms the engine's live teamed runs (`Command::LiveTeamRuns`), replays each from its `stream_floor` and then tails (§4.7, one mechanism); an attempt claimed before this process booted is dead, and its unaccepted findings are re-raised on the unit's next attempt as `finding.raised{carried_from_attempt}`. A run whose `path.started` has aged out is a stream gap: an attempt whose earlier rows are gone folds `final_pass:"stream_gap"`, which pauses. On an attempt's `step.completed` the supervisor runs the final pass — one final batch per member, re-confirmation (`finding.settled{superseded}`), the hold round (exactly one `finding.settled{held|withdrawn}` per unaccepted finding; silence is `held`), one council per unresolved HIGH (`council.called` with a transcript of the finding's own rows, then `council.ruled`; no seats, a failed call, a timeout or the `MAX_DISPUTES` cap are each a `no_verdict` with its reason) — and publishes `ledger.folded`, the fold of the attempt's rows plus its overlays. A fold that misses its deadline is never published: it is tombstoned (a spooled one by the cursor loop, before any lane drains). An S fact that never reached the outbox, or one still waiting in it at the fold, makes the ledger `stream_gap`; the worker's own timeout synthesis is `stream_gap` too while any fact of the run is still spooled. Finding ids now carry the enclosing anchor (git's funcname heuristic; a file-level finding keeps the pre-anchor id) and `finding.raised` its computed `line_key`. The attempt runner publishes the PA's `ADVICE` lines as `advice.answered`, its `HELP:` lines as `help.requested` (a member answers with `help.answered`), and on a review its `STEP` line as `step.reviewed`, all before `step.completed`; the step-boundary block now also renders the team's answers (`help.answered`, `council.ruled`, `change.requested`) that no later step of the seat was shown, and labels carried findings. The ACP carrier publishes `checkpoint.reached` and sources its steer from the attempt's `finding.raised{high}` rows, recording one `advice.delivered{channel:"acp_steering"}` per carried finding. **Member steps (§8.8):** an `owner:"team"` step of a team run is placed on a member seat (never the PA's; none ⇒ `NoEligibleSeat`), passes its own gate with the member as its creator, and counts only once the PA's review turn (the unit's next attempt, on the PA seat, no judge) answers `STEP <id>: ACCEPT`; `REJECT to:member` reworks it with the reason as its amendment, `REJECT to:pa` (or the third rejection) re-plans it onto the PA, and a member `HOLD` convenes a council (`trigger:"member_step"`): YES counts it, NO keeps the rejection, no verdict pauses `team_dispute`. **`team_dispute` (DES-001 §6.7, #13):** the fold withholds `gateDecided{allow:true}` + `unitDone` and the cursor stays on the unit; approve publishes the human's `gate.decided{kind:"team_dispute"}` (a required fact) and only then emits `resumed`, `gateDecided`, `unitDone` and advances — never a re-dispatch; amend reruns the creator; reject cancels. **Deleted:** `TeamCmd`, `TeamHandle`, `StepRunner::team_finish`, `spawn_supervisor` and its hold-before-attach buffer, the steer mailbox, the per-run `TeamPlan` parameter, and the CoreEvents `unitCheckpoint`, `monitorAttached`, `monitorFinding`, `adviceDelivered` and `workerAdviceResponse` (team communication is the `wicked.team.*` stream; crew relays it as `teamEvent`).
- **The plan approval gate (DES-TEAMING-002 seam T3).** A launch can carry a user-composed plan (`LaunchSpec.plan` / core-ts `planJson`: `{steps, touch?, override?}`, a step's `id` defaulting to its catalog id), and a launch naming a preset now goes through the same pipeline: `plan.proposed` → the intent score from the declared `touch` against the run's graph at its base commit (a creator plan with no `touch` scores 100, "no declared scope"; no usable graph fails closed at 100) → floor fill → compose into the per-run def `<run>:plan-1`, registered through `register_composed` (so the run is a TEAM run) → the §8.6 approval matrix. Manual mode (`humanConfirm` `all`/`before:N`) always pauses; auto mode (`none`) pauses when the plan is high risk (band 70-100 or a destructive signal) and otherwise publishes `plan.accepted{by:"engine"}`; a floor override is recorded in manual mode and refused in auto mode. The pause is `awaitingHuman{gate_kind:"plan_approval"}` (new `PauseReason::PlanApproval`, beside P1's `team_transport`) before the first not-yet-dispatched unit, keyed by `gate_id = g-<run>-<gate_seq>` from P1's one gate counter (`RunTeamState.gate_seq`, same batch as the pause); plan state on `AgentSession.team_plan`, so a restart keeps the gate open. `confirm_gate` reads the open row's `gate_kind` first: approve and an accepted `HumanDecision::EditPlan` (core-ts `confirmGate(…, planJson)`, accepted directly as rev n+1 with floor phases added) release the unrun cursor unit once, with no attempt bump; a refused edit publishes `plan.refused` and re-opens the gate under a new `gate_id`; reject cancels. **The facts go through P1's `TeamBus::publish` only** (no new CoreEvent): the launch's `plan.proposed` / `path.scored` follow the run's `path.started`; `plan.accepted` is P1's required transition, now filled from the accepted plan (band, `high_risk`, steps with provenance, `by`, override); the plan gate's `gate.decided` is the required resume fact (a failure past the bound pauses `team_transport`); `gate.opened` and `plan.refused` ride the FIFO; an un-teamed run publishes none and its gate works the same. A delivering run hands its `deliver` step with the launch (`LaunchSpec.deliver_step` / core-ts `deliverStepJson`, only with a plan or preset — otherwise refused): it is appended to the plan and puts `deliver` in the floor, so a delivering preset run stays one gated team plan instead of a separately composed def. core-ts gains the `Core.supportsPlanLaunch()` static for launchers to key on (napi ignores undeclared fields). **Behaviour change:** a preset launch (`feature`, user presets) is now floor-filled and, since a preset declares no `touch`, pauses for plan approval even in auto mode; the straight-through `Core::launch` refuses a plan or preset launch. `gate.opened{plan_approval}.reviewing_ord` is now nullable (a launch plan reviews no unit).
- **The worker-thread seam (DES-TEAMING-002 seam T5).** Every team unit's worker thread (in-process and the bus worker, one seam: `run_unit_and_judge`) publishes `step.claimed` before the turn and `step.completed` after it, both R facts through P1's `TeamBus::publish`. `step.claimed` is required: past the bound the attempt's runner lane is tombstoned first and the attempt runs un-teamed with the reason on its snapshot; if the tombstone cannot be written the step fails before its turn. The step-boundary injector reads the run's stream once per step and hands the worker a `[team advice]` prior-context block with every raised finding that has no `advice.delivered{outcome:"injected"}` on any channel (8 KB cap), publishing one `advice.delivered{channel:"boundary"}` row per rendered finding. The gate wait polls for S's `ledger.folded` of the attempt for at most `FINAL_PASS_BUDGET` (floored at 30 s in production) and, on timeout, synthesizes DES-001 §4.7's fail-closed ledger from the attempt's own rows without publishing it (`stream_gap` when the stream is unreadable or incomplete, which pauses). The snapshot rides `UnitEvidence.team` and is persisted on `WorkUnit.team` (ledger, transcript, `ledger_ref`, `ledger_source`); the actor merges it with its dispatch stamp (downgrade only; a teamed stamp with no ledger folds as `stream_gap`). The engine publishes `gate.opened`/`gate.decided{kind:"unit_review"}`, and a gate that approved a unit whose ledger pauses opens `gate.opened{kind:"team_dispute"}` and pauses the run `team_dispute`. `team::runner::render_for_gate` puts the ledger and a ≤16 KB transcript inside the judge's WORK fence and into an evaluator's prior context. The judge excludes every ledger author and corroborator (instance and cli key) on the inline pinned and default paths; the bus request carries `excluded_seats`, and a response that does not name a judge outside them is a DENY. `run_team` units gain `ledgerRef`, `finalPass`, `teamPause`, `findings`. No new CoreEvent.

- **Reliable team publishing (DES-TEAMING-002 seam P1).** `TeamBus::publish` (`src/team/publish.rs`) is the one wrapper every team publisher calls: a fact the bus refuses is spooled to `<state home>/team-outbox.ndjson` through the SAME writer as the emit outbox (`wicked_apps_core::emit::spool_to`, a `EMIT-DEADLETTER:` line on stderr; the record adds `idempotency_key`, `run_id`, `owner`, `ord`, `attempt`), retried on a bounded schedule (5 attempts at 1/2/4/8/16 s), and drained per publisher and run in emit order (FIFO: a `gate.decided` can never land before its `gate.opened`). A replayed line is re-parsed and its key rebuilt; a mis-keyed line is refused. Tombstones (`superseded` by key, `superseded_run` by run/owner/attempt) live only in the outbox and are honoured by the drain, `Core::replay_team_outbox` and live publishes alike; a `path.ended` appended after a run tombstone still goes. The engine's facts go through the `TeamPublisher` thread, which acknowledges each to the actor (`TeamPublished` / `TeamTransportFailed` / `TeamSuperseded`); the actor never opens the bus and defers the gated step (`Progress::Deferred`). Required transitions fail closed: a team run dispatches nothing before its `path.started` is acknowledged — past the bound the run tombstone is written and only then `transport: none` is persisted (`AgentSession.team`, and `transport: none` stamped on every unit's snapshot at dispatch); `plan.accepted` past the bound pauses the run `gate_kind: team_transport` before the plan's first unit; that pause answers approve (retry, carried by the gate's own required `gate.decided` — failing again keeps it paused, no `Resumed`), approve with amend `"continue without team"` (tombstone, then un-teamed) or reject (tombstone, cancel, only `path.ended` published). No bus at boot = every team run un-teamed with `ledger_source: no_bus`, nothing spooled. Boot reconciles a live team run with no acknowledged `path.started`: tombstone first, then `transport: none`, before the publisher drains. No new CoreEvent. Reads: `Core::run_team` (core-ts `runTeam`, the state behind crew's `GET /api/v1/runs/:id/team`), `Core::live_team_runs` (never lists an un-teamed run), `Core::replay_team_outbox` (core-ts `replayTeamOutbox`). `team-outbox.ndjson` joins the state-home registry. Every §4.8 row has a named fixture (`row1_…` – `row12_…`).

- **Presets (DES-TEAMING-002 seam C2).** A preset is a saved phase selection: a named `steps[]` over the phase catalog. It is stored in the core store as a `Node(Other("plan_preset"))` row with `{name, scope: "global" | "project:<id>", steps[], created_by, updated_at}` (`src/preset.rs`). You write presets with `Core::put_preset`, `delete_preset` and `list_presets`, which are commands through the actor. `put` refuses a bad name, steps that do not compose over the catalog (`preset_invalid_steps: <catalog reason>`), an unknown project, and a global write to a built-in's name (`preset_builtin_readonly`). `delete` leaves a tombstone, because the store has no node deletion, and refuses a built-in. `list` returns the global rows, with a project's rows replacing them by name. The built-in presets are code data (`catalog::builtin_presets`). They are written to the store at actor boot, idempotent by name, with `created_by: "builtin"`. This PR seeds one built-in, `feature`, which is C1's §11.2 mapping and pinned against `tests/fixtures/catalog/mappings.json`. Each other consumer's preset lands with its M-seam. **`LaunchSpec.workflow` now names a preset first:** the launch's project row, then the global row, composed over the catalog, and only then a registered def. **Known behaviour change, pulled forward from M1: a `feature` launch now puts its `test` and `review` units on the evaluator role (they were neutral)**, because `feature` now resolves to its built-in preset, which is the catalog composition with §11.2's two bold cells. These units are therefore routed to an evaluator seat distinct from the creator where the roster has one. The rest of `feature` is unchanged: its phase ids, order, kinds, gates and pins. A name with no preset still launches its def, and an unknown name is still refused. The campaign driver and the bus launch bridge reach the same resolver. **core-ts:** `putPreset(name, stepsJson, projectId?, createdBy?)`, `deletePreset(name, projectId?)`, `listPresets(projectId?)`.

- **The phase catalog and `plan::compose` (DES-TEAMING-002 seam C1).** `src/catalog.rs` holds the twelve phase types of §8.3 as `PhaseDef` data (`understand`, `test_plan`, `design`, `architecture`, `build`, `produce`, `test`, `review`, `critique`, `security_review`, `run`, `deliver`). The evidence-floor pin now sits on the catalog entries: `build`, `test`, `review` and `security_review` carry it. `security_review` runs the garden QE security specialist, `wicked-garden-qe-security-test-engineer` (Q6). `plan::compose(catalog, &PlanSteps)` is the only constructor of a per-run def. A step may only make its entry stricter: raise the gate, add or swap a pin, or set `executes_code`. Every step field is classified once, in `STEP_FIELD_RULES`. `role` is fixed and `kind` may be set only on `run`. `gate`, `validator_pin` (add or swap, never remove), `executes_code` and `required_deliverables` (may only grow) are tighten-only. `instructions`, `skill_ref` and `allowed_skills` may be set only on an entry that leaves them unset, so a `security_review` step cannot swap in a non-security skill. `executor` is allowed only on the Tool entries, which require it. `gate_type`, `depends_on` and `owner` are free. A loosening step is refused with a named `PlanRefusal` reason, and restating the entry's own value is a no-op. The composed def is then judged by `WorkflowRegistry::register`. `PhaseDef.owner` / `WorkUnit.owner` (`StepOwner`: `pa` by default, or `team`) is copied onto the unit the same way `role` is. It is skipped on the wire when it is the default, so every shipped workflow file and every persisted unit serializes byte-identically. `tests/catalog_compose.rs` composes all 19 §11.2 consumers. Each composed def equals today's def per phase except §11.2's eleven bold cells, and migration cleanup is pinned as `build`. Nothing launches through the catalog yet: no consumer is migrated and no workflow file is deleted.

- **T0 bus handoff, engine half (DES-TEAMING-002 T0, rev 11).** The engine can now be handed a bus on every boot without changing what a default daemon does. **(1)** The gate judge's bus round-trip (`wicked.gate.eval.requested`, 180 s fail-closed) is used only over a bus exec mediation actually ARMED for the unit (passed by the caller), never from process env; before this, the variable by itself rerouted every evidence-floor-pinned judge to a responder no product runs. **(2)** The actor never opens the bus. `Core::spawn*` arms the launch bridge on the caller's thread with a bounded handshake (`BUS_ARM_TIMEOUT`, 2 s): the bridge thread opens the bus and reads `MAX(event_id)`, and `spawn` returns only once the bridge polls from that event-id floor — so a request emitted after `spawn` returns is delivered and a row already on the bus is never launched, whatever its `emitted_at`. A bus that does not answer in time leaves the bridge not armed (`Core::bus_bridge_state`, core-ts `busBridgeState()`), never a guessed start point. Exec mediation's init runs on a bus thread, so a locked bus no longer stalls the first command by the 5 s busy timeout. **(3)** One connection per bus file per process, never closed (`BusDb::shared`; `BusDb` clones share it; a bus file recreated under the same path — a different file identity, `(dev, ino)` on unix, creation time on Windows — gets a fresh handle and the old one is leaked), because crew's better-sqlite3 seams share the file in the same process and any close drops the process's POSIX locks (the F-E2E-021 class). A source-guard test fails the build on a production `BusDb::open`. The armed bridge has one owner: dropping it stops and joins its thread, so an actor that returns early (no store) leaves no poller running. The pinned judge follows the bus exec mediation ARMED for the unit (the cli-runner's own bus, the actor's armed publisher's) and never re-reads process env, so the env-free `Core::spawn_with_engine_exec` entry judges over its bus, and `WICKED_BUS_EXEC` with a bus exec cannot initialise keeps the in-process judge inline instead of denying on the missing bus. **core-ts:** `Core.busConnectionStats(path)` reports the one connection; crew keys the handoff on its presence.

- **Teaming S2: read-only monitors watch a running unit at tool-call checkpoints (#601, DES-TEAMING-001 §4).** Three additive CoreEvents, nothing else on the wire changes. `unitCheckpoint {session, ord, attempt, seq, toolCallId, kind, title, status, paths}` is emitted by the ACP carrier at each TERMINAL `tool_call_update` (`completed` | `failed`) of a TEAMED unit — `kind`/`title`/`locations` remembered from the earlier `tool_call` frame, since the terminal one repeats none — and never for a non-teamed unit or per token. A per-daemon supervisor (`src/team.rs`) subscribes to the engine's own fan-out and batches: a monitor starts at most one batch per 60 s, only after a tree-changing checkpoint (`read`/`search`/`fetch`/`think` never count), never while one is in flight, at most 10 per attempt (exhaustion is `monitors[].status: "budget_exhausted"`); each batch snapshots the worktree once through the pinned git dir, and an unchanged tree id costs no session and no model turn. A monitor is a warm READ-ONLY ACP session on a seat instance distinct from the creator (`claude#2`, via #605), admitted only when its adapter is `acp_input_governance: true`, judged by the chat boundary (its private scratch root is the only write root; the worktree is a read root) and emitting no chat events; a refused candidate is `monitorAttached {status: "failed", error}` and starts no process. Every `FINDING` a monitor replies with is checked mechanically — strict parse, the `high`/`medium` bar, `evidence` equal to line `line` of `path` in the snapshot tree — and deduplicated on the line's TEXT (`findingId = f-` + 16 hex of sha256(path, normalized evidence)), a second monitor recorded in `corroboratedBy`; only survivors are emitted as `monitorFinding`. `StepRunner::team_finish` (default `None`) runs the bounded final pass on the settled tree — summoning monitors for a unit that had none (the wrapped carrier), re-confirming every finding (`finalLine`, or `superseded`) — and returns the `TeamLedger`. Advisory only: no injection (S3, #602), no gate input (S6, #603), no fold change. The monitor count and candidates are a plain `TeamPlan` parameter (`AcpStepRunner::set_team_plan`) until S4/S5 land, so no production unit is teamed yet.

- **Per-phase distribution no longer convenes a council; a council now rules only on a concrete disputed decision (#590 S5).** Each seated unit takes the first eligible seat its skills admit, in roster order, and records the new `RoutingInfo::Teamed { winner }` (wire `{"method":"teamed","winner":"<seat>"}`; `unitDistributed.routingMethod: "teamed"` with `agreementPct`/`returned`/`seated`/`dissent` `null`). No ballot is dispatched and no council event is emitted to route a unit. The evaluator≠creator fence (`enforce_evaluator_distinct`) is unchanged: a review/test unit on a builder seat still moves to a non-builder seat (`evaluator_distinct`), is disclosed (`creator_seat` / `same_cli_instance`) on a bench-free roster with no distinct seat, and is refused (`NoEligibleSeat`) when a bench empties the pool. The routing council's code is deleted, not flagged off: `distribute_one`, the verdict parser, the ballot ledger (`SeatLedger`, the ballot-bench rules) and the reassign that bench drove; the `dispatcher`/`relay`/`operational_home` parameters leave `distribute_units_on*`, `plan_and_distribute`, `run_session`, `launch_run_inner` and the campaign seams. An operator reassign (`{cli: null}`) re-routes over the WHOLE plan so the fence still sees the run's builders. The one council entry point is `Core::convene_decision(DecisionRequest { session_id, ord, question, options, evidence }, clis) -> DecisionVerdict { winner, consensus, agreement_pct, returned, seated, dissent, no_ruling_reason, task_id }` (`src/decision.rs`), which reuses `wicked_council::Worker`, the engine's injected dispatcher (production `RealDispatcher::from_env`, load-scaled ballot budget) and the claude-ballot deny fence; nothing calls it yet (S6 will). `Council` and `Degraded` stay in `RoutingInfo` so recorded runs still load. core-ts: `UnitDistributedEventJson.routingMethod` gains `'teamed'` (additive; wicked-crew's contract must accept it first).

- **The repo-checks floor now runs `cargo fmt --all --check` before `cargo test` for any Rust workspace, matching CI step one (core#551).** Every governed Rust delivery was exposed to a CI failure at the first step — `cargo fmt --check` — even though the floor passed: a formatting drift that CI caught on all three OSes was invisible to the floor because the floor detected only `cargo-test` from `Cargo.toml`. The formatter check is now auto-detected from `Cargo.toml` (the same signal the test check used) and runs first, before tests, so a creator sent back to format gets the denial with the diff tail rather than reaching CI. `cargo fmt --all --check` is used to match CI exactly and works for both workspace and single-crate manifests. A repo can declare `"formatter": false` in `.wicked/checks.json` to disable it, or supply an explicit command; the existing `"test"` override does not touch the formatter slot. The fix also covers core#547 (the formatter was not expressible in `checks.json`). Two new tests pin the behaviour: `unformatted_rust_fails_fmt_floor` (red on origin/main, green after) and `formatted_rust_worktree_passes_fmt_floor` (control, must stay green).

- **A seat instance now runs on the ACP carrier in its own configuration home (#591, the ACP-spawn KNOWN GAP; prerequisite of DES-TEAMING-001 S2).** On `d5d9708` a `claude#2` unit that reached the ACP spawn found no registry record — `registry_record` in `src/acp_runner.rs` matched the exact key only — and fell back to the wrapped carrier; and had it found one, `start_acp_process_with_write_roots` resolved the configuration root with `seat_config_for(seat_cli)`, the PRIMARY instance, so it would have run in `<base>/claude` beside the creator. Both reproduced before the fix. `registry_record` now applies the same two-step `[cli_key, seat_cli_key(cli_key)]` lookup the wrapped carrier uses (an exact record under the instance key still wins), and the spawn takes the roster seat key and resolves `seat_config_for_seat(seat_cli, seat_key)`: a secondary claude instance runs with `CLAUDE_CONFIG_DIR = <base>/claude-2`, created, re-sanitized and fenced by the one writer the council ballot already uses for that home (`ensure_secondary_instance_fence`, #595 — no second copy). The primary `claude` seat is unchanged. The codex skills-home population and the not-authenticated login hint read the same instance-keyed root. `a_seat_instance_key_resolves_its_clis_record_on_the_acp_path` and `a_secondary_claude_acp_worker_runs_in_its_own_fenced_sanitized_instance_home` failed on `d5d9708` and pass now. Per-instance sign-in (wicked-crew#615) is unchanged: a `claude#2` home still needs its own login.

- **A worker's `AskUserQuestion` now reaches the decider instead of being auto-cancelled (#594).** We advertise `elicitation: {form: {}}` to `claude-agent-acp`, which is what enables the model's `AskUserQuestion` tool, and then `validate_elicitation_schema` cancelled every request that tool produces: it required exactly one property (the adapter always sends two per question, `question_0` plus a free-text `question_0_custom` companion), read options from `enum` (the adapter uses `oneOf`) and rejected multi-select `type: "array"`. The validator now accepts the adapter's real shape for one question: the `<field>_custom` companion is recognised and left unfilled, single-select options are read from `oneOf`/`anyOf` `const`s (plain `enum` still works), and a multi-select `array` surfaces its `items.anyOf` options with the chosen option delivered as a one-element array. The question rides the existing path (`ElicitationCreated` to crew's `/runs/:id/elicitation` to studio's prompt to `resolve_elicitation`) and the answer goes back under `question_0`. The same `oneOf` read also gives the adapter's refusal-fallback dialog its two options where it used to fall through to free text. Shapes the one-answer surface cannot carry still fail closed, and a cancel now says why in the turn output: a request with more than one question, a non-string/array type, an option list that is not all strings, or an array with no option list. A `_custom` field only counts as the companion when the adapter's `_meta._askUserQuestionCustomAnswer` marker names its base field, and options that registration would drop (empty, or over 512 bytes) do not count, so a select left with none cancels rather than surfacing an unanswerable prompt. Pinned by `tests/fixtures/claude_agent_acp_0_73_0_ask_user_question.json`, which is the adapter's own `askUserQuestionsToCreateRequest` output, replayed through a mock bridge that asserts the exact accept payload.

- **Three bugs on the secondary-instance path are closed (#595).** All three were present on `c163cf9` and reproduced before each fix. **(1) Wrapped carrier resolved the primary config home for every instance.** `seat_config_for_carrier(&binary)` passed an empty seat key, so `seat_config_for_carrier_seat` always resolved `<base>/claude` — a `claude#2` wrapped worker shared the primary worker's config home. The call site in `exec` (`execute_wrapped.rs`) now passes `&cli_key`, so `claude#2` resolves `<base>/claude-2`. `a_secondary_claude_wrapped_worker_uses_its_own_instance_home_not_the_primary` reproduces and pins the fix. **(2) Registry lookups in `seat_posture_from` and `worker_os_sandbox_enabled` matched on the exact key only.** `codex#2` found no registry record, `trust_flags` defaulted empty, and the OS-sandbox flag was silently read as `false`. `resolve_invocation` in the same file already applied the two-step `[cli_key, seat_cli_key(cli_key)]` loop; both functions now mirror it exactly. Sweep over every `.find(|c| c.key == …)` in `execute_wrapped.rs`: only these two lacked the fallback (the remaining sites operate on roster membership or engine-internal constant keys). `secondary_instance_inherits_trust_flags_from_its_cli_registry_record` reproduces and pins the fix. **(3) A secondary claude ballot's instance home (`<base>/claude-2`) was unfenced.** `ensure_shared_worker_fence` (in `acp_runner`) writes only `<base>/claude`; the council dispatch for `claude#2` ran under `<base>/claude-2` without a `settings.json`. New `ensure_secondary_instance_fence(seat_key)` in `execute_wrapped.rs` writes the identical shared deny rules to the instance home (no-op for primary instances and under the inherit hatch); `distribute_units_on_benched` calls it for every secondary claude ballot before the roster is handed to the council — same fail-closed pattern as `ensure_shared_worker_fence`. `acp_runner.rs` and `actor.rs` are untouched. `convening_a_secondary_claude_ballot_writes_fence_to_the_instance_home` reproduces and pins the fix. The KNOWN GAPS note in the #591 entry is updated: the wrapped-carrier path IS now wired for secondary instances; the ACP spawn path is wired since the follow-up below, and `next_failover_seat` is the one gap that still applies.

- **A seat key is now an INSTANCE identity, so one cli can hold more than one seat — with its own configuration home and its own disclosure (#591, seams S1–S3).** A run's worker pool was capped at one seat per cli, so parallelism was bounded by how many vendors were signed in and a degraded seat could not be replaced by another instance of a healthy one. Two identity collisions made it so, and BOTH were reproduced on `origin/main` before anything changed. (1) `enforce_evaluator_distinct` builds `builder_clis` as a `HashSet<String>` of `assigned_cli`; two records spelled the only way main's roster could spell two instances — the SAME `key` — collapse to one entry, so a review unit found no seat distinct from its builder and stayed on it (`same_seat == [2]`). (2) `invocation_of` resolves with `.find(|c| c.key == key)`, so those two records resolved silently to the FIRST template and the second instance's own was unreachable. **S1**: a seat key is `<cli>` or `<cli>#<instance>` (`claude#2`), the cli key is its prefix (`wicked_apps_core::spawn::seat_cli_key`) — a derived attribute rather than a second roster field, which keeps the mapping total for an operator's own `my-claude` and keeps the configuration-home derivation injective. Routing, `assigned_cli` and the wire carry the INSTANCE; the predicates that are about the MODEL read the cli key: `seat_is_claude` now asks both identity resolvers about `claude`, not `claude#2`, which would have found no registry record and barred every second claude instance from every Claude-only review unit. A roster that names one key twice is REFUSED at plan entry (`refuse_duplicate_seat_keys`, before any routing, including for an all-tool plan) rather than disambiguated — an identifier that names two seats is not an identifier — and the refusal names the key and the `claude#2` remedy. **S2**: the whole seat-configuration decision is keyed on the instance, so `claude#2` resolves `<worker home>/claude-2` and EVERY configuration-home variable (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, `COPILOT_HOME`, the XDG trio, `HOME` for agy) is aimed inside that root. This is a PATH change only: it moves where a cli reads its configuration from and touches no credential store. The instance suffix is `[A-Za-z0-9_]+` and an unacceptable one is REFUSED, never sanitized — a sanitizing map would fold `claude#2` and `claude#/2` onto one directory, which is the isolation silently undone — and `refuse_symlinked_home` and `hardened()` are unchanged: a planted link at an instance root is refused exactly as at a base one, constructed and asserted rather than assumed. The council ballot spawn passes the seat's key, and `default_login_invocation` derives the COMMAND from the cli and the DIRECTORY from the instance (choosing both on the whole key would leave every second instance with no sign-in surface; resolving the root on the cli key would send an operator to sign in a directory no second instance runs under — the F-013/F-010 mismatch that derivation exists to prevent). **S3**: `unitDistributed.distinctnessFallback` gains a second value, `"same_cli_instance"`, emitted when a review/test unit IS on a seat distinct from every builder seat but that seat runs a builder's cli (`claude#2` grading `claude#1`). Instance distinctness removes the creator's CONTEXT, not the model's blind spots; accepting it silently as model-distinct is the silent degradation this field exists to prevent. `"creator_seat"` dominates when both would apply, so a one-seat roster still discloses the stronger failure. The closed token set is corrected in all four places it lives, together: the Rust event doc (`src/event.rs`), the core-ts key list (`crates/wicked-core-ts/src/lib.rs`), the PUBLISHED `.d.ts` and the GENERATOR that emits it (`scripts/finalize-dts.mjs`, edited then REGENERATED, not hand-edited), plus the compile-time assertion in `types-test/`. One regression was caught and pinned on the way: threading the seat key through `seat_config_for_carrier` resolved the worker home base EAGERLY, which began refusing every non-claude ballot under a relative `WICKED_WORKER_HOME` (a cli with no configuration home of its own must not be refused for a base it does not use); the base is now resolved lazily and `a_rootless_cli_is_decided_without_resolving_the_worker_home` pins the ordering at the resolver. **KNOWN GAPS, stated rather than implied.** The worker SPAWN path (`src/acp_runner.rs`) resolves a seat's registry record, ACP config and configuration root by the key it is handed, so a `claude#2` unit would find no registry record and fall back to the wrapped carrier with the roster's own template; and `next_failover_seat` (`src/actor.rs`) excludes creator SEATS, so a failover onto another instance of a creator's cli is instance-distinct but emits no `same_cli_instance` disclosure. Both files were being changed concurrently by the ACP elicitation re-land and are deliberately untouched here; wiring them is the remainder of #591 alongside S4 (pool policy) and S5 (per-instance login, wicked-crew#615). The wrapped-carrier path is now wired (#595) and so is the ACP spawn path (the #591 ACP follow-up above); `next_failover_seat` remains the open gap.

- **A seat whose `verified_version` pin no longer matches the installed build now says so on every turn that runs on it, naming both builds (#581).** The pin fails a drifted seat's ACP input governance closed, by design - but the only disclosure was a per-turn `governanceUnenforced` emitted under `gate_ctx.is_some() && !proc.governance_verified`, i.e. only for a GOVERNED unit, and its message named neither the pinned nor the installed version, so an operator had to find the constant and run `--version` by hand to learn what had drifted. An ungoverned unit said nothing at all. The spawn-time probe now keeps what the binary reported (`VersionPinProbe { matched, observed }`), an `AcpProcess` carries the mismatch as `version_pin_drift`, and ONE disclosure site - placed after the read-only reroute, so a unit sent to the wrapped carrier never claims to have run unchecked - emits `governanceUnenforced` for every turn that actually starts on the drifted bridge, governed or not. A governed turn adds the per-unit consequence. The reason names the pinned build, what the binary reports (or that it did not answer `--version`, or that it printed the version somewhere other than the first line, which is what the pin compares), the configured binary and where it resolves (distinguishing a bare name that is not on PATH from an absolute path that does not exist), and what to do. A seat that claims no input governance discloses nothing: its pin gates no admission, and such a seat never reaches a gated turn. The `matched` comparison itself is deliberately UNCHANGED (still the first line, byte-for-byte after trimming): reading further for the disclosure is a readability fix, and widening what counts as a match would loosen the admission gate. KNOWN GAP, stated rather than implied: the CHAT path (`chat_open` / `chat_ensure_one`) spawns through the same function but emits no `governanceUnenforced`, so a drifted seat still opens a chat silently. The event is unit-shaped (`ord`, `attempt`); wiring chat needs a decision about what those mean there, or a different event. Wire shape unchanged - no new event type, no new field; `governance_verified` keeps its meaning. NOTE: the opencode pin is deliberately LEFT at `1.17.18` although `1.18.31` is what installs today. The pin's value is entirely what it was proven against (oq-opencode-acp-002); moving it without re-running that proof would assert a verification nobody performed. Re-proving 1.18.31 remains open on #581, as does carrying the date/method of proof alongside the pin.

- **The dead same-seat `degradedReason` disclosure is removed and three stale comments in `distribute` now say what the code does (#567).** `distribute_units_against_benched` carried an F-7R3-001 disclosure that appended an "evaluator≠creator not enforceable ... stays on creator seat" note to `degradedReason` under `!benched.is_empty() && same_seat.contains(&u.ord)`. core#560 replaced that disclose-and-continue policy with a refusal: the guard above it returns `NoEligibleSeat` whenever `!same_seat.is_empty() && !benched.is_empty()`, so everything past it satisfies `same_seat.is_empty() || benched.is_empty()` and the disclosure's condition is false either way. Neither binding is mutated in between, so the branch was unreachable - confirmed mechanically: an `unreachable!()` planted in it was not hit by any of 1074 lib tests, while the three existing fail-closed tests (one per bench source: launcher, ballot, worker) construct precisely the state it described and all get `Err(NoEligibleSeat)`. It is deleted rather than widened into reachability: the refusal is the safety property (a benched roster must not let a seat grade its own work), so a reachable disclosure would mean regressing #560. NO BEHAVIOUR CHANGE - the only non-comment lines removed are the dead branch. The three comments that described the removed behaviour are corrected: the loop header (which advertised the same-seat disclosure), the `distinctnessFallback` comment (which said only the "ballot-bench case" was fail-closed, when all three sources are since #560), and rule 2 of the function's doc header (which said a review/test unit "stays on its creator seat" with `degraded_reason` saying so when a bench emptied the pool - it is refused instead). The surviving reachable path is unchanged: a BENCH-FREE roster with no seat distinct from the builders keeps `degradedReason: null`, the gate's UNGATED disclosure, and `distinctnessFallback: "creator_seat"`. That path is wider than a too-small roster and the comments now say so - it is also reached by a roster of two or more seats where every seat was assigned a Build/Recon unit, and by one whose only non-builder seats the unit's skills refuse. Only the all-seats-built shape ALSO warns on stderr: `warns_about_missing_evaluator_seat` requires `roster_keys.len() >= 2`, so a one-seat roster is silent by design (pinned by `a_single_seat_roster_is_unchanged_and_never_warned_about`). The same stale claim - that a bench emptying the pool sets `distinctnessFallback`, with `degradedReason` naming which - lived in three places, and all three are corrected together: the Rust event doc (`src/event.rs`), the PUBLISHED TypeScript surface (`crates/wicked-core-ts/index.d.ts`) and the generator that emits it (`crates/wicked-core-ts/scripts/finalize-dts.mjs`). The generator was edited and the `.d.ts` REGENERATED from it, not hand-edited, so the next build cannot reintroduce it; the existing `hand_authored_dts_is_in_lockstep_and_declares_every_unit_distributed_key` test is what holds those two together.

- **The tool-child registry now tracks every live tool-child pgid instead of overwriting (#577); the leader-exit orphan of #575 does not reproduce.** `ElicitationMaps.tool_child_pgroups` was `HashMap<String, u32>` and `register_tool_child` overwrote unconditionally, on the premise that one live tool child per run is an invariant. It is not. `ReassignUnit` advances the launch sequence, drains the registry with `take_tool_child_pgroups`, and dispatches the replacement while a superseded attempt sits in the window between `proc.spawn()` and its own registration: the drain finds nothing and two tool children are live at once. Nothing orders their two registrations — the superseded attempt's worker thread only has to be off-CPU across the replacement's dispatch and spawn — so the SUPERSEDED attempt can register second, and the overwrite then evicted the *replacement*, the live one. Its own `on_done` next deregistered its own pgid, whose compare-and-remove matched and emptied the run's entry, so a later cancel took `[]`, reported `toolChildrenKilled: 0`, and left a live tool child running that nothing could reach — the exact escape #500 closes (a cancelled run's deliver script committing and pushing under the daemon's token). The storage is now `HashMap<String, Vec<u32>>` and holds what IS live rather than what is expected to be: `register_tool_child` appends (idempotent on a repeat of the same pgid), `deregister_tool_child` removes only the caller's own pgid and leaves any other live one in place, and `take_tool_child_pgroups` returns them all — the callers already loop `for pgid in pgroups { kill_pgroup_graceful(pgid) }`, so a cancel during the race now kills both groups. `register_tool_child` is `#[must_use]` and returns the pgids that were already live for that run (empty in the ordinary case); `on_spawn` logs when it is not empty, because co-residency is rare and worth knowing about even though it is now handled. Deliberately not a panic: a worker-thread panic while holding the lifecycle mutex would be worse than the condition it reports. **On #575** (a tool child's pgroup deregistered when its LEADER exits, orphaning backgrounded work): probed against the real `run_tool_cmd`, three runs, and the backgrounded process is already dead when the call returns — the `Ok(true)` arm kills the whole group before collecting the status, while the un-reaped zombie leader still reserves the pid that is the group id, so the group kill lands before `on_done` deregisters anything. The premise does not hold on unix and nothing is changed for it; a regression test (`a_natural_leader_exit_still_takes_everything_it_backgrounded_with_it`) now pins that ordering, since the group kill on an already-exited child reads like a redundant line.

- **The 500 ms graceful SIGTERM window is now real: the tool worker no longer SIGKILLs the child out from under the actor's kill (#576).** SUPERSEDES the "Do not rely on the 500 ms window" caveat in the #500 entry below — that caveat described this defect, and it is now fixed. `kill_pgroup_graceful` (actor thread) sends SIGTERM and polls up to 500 ms, but the background tool thread polls its child every 50 ms and, on the `Ok(false)` arm (child still running — possibly inside its own SIGTERM handler), called `kill_child_tree` → an immediate `killpg(pgid, SIGKILL)`. The group was therefore SIGKILLed within 0–50 ms of the cancel; the actor's poll then found the group gone and returned from inside its SIGTERM window, and a comment attributed a graceful death that had not happened. A tool child that flushes buffers, removes temp files, or stops its own subprocesses on SIGTERM was killed mid-cleanup. That arm now calls `validator::kill_after_stop(child, actor_kill_grace(reason))`: for the stop reasons the actor escalates for — `cancelled` (`cancel_run`: `CancelRun`, campaign cancel/fail-fast, human Reject, governance Deny) and `superseded` (`ReassignUnit`) — the worker polls `has_exited_unreaped` for up to `ACTOR_KILL_GRACE` (1 s, derived from the actor's 500 ms SIGTERM poll + 200 ms SIGKILL confirmation + slack) instead of signalling, letting the actor's SIGTERM land first. On `shutdown` — where `Command::Shutdown` only sets the flag and never kills a tool child — and on non-unix, the grace is `None` and the kill is immediate exactly as before. **The grace is a bound, not a leak:** after it (or the moment the leader exits) the worker still calls `kill_child_tree` + `reap_bounded`, so the whole group is force-killed and the child reaped before the phase returns — a cancel whose pgid was never registered still ends with a dead child, and background work the leader left in the group still dies with the phase. Worst-case added latency for a stop: 1 s, only when nothing else kills the group. The three stop words are now the named constants `STOP_CANCELLED` / `STOP_SUPERSEDED` / `STOP_SHUTDOWN` (same wire spellings) so the kill policy and the predicate cannot drift apart. `kill_pgroup_graceful`'s return value is documented as reporting DEATH, never its CAUSE — it holds no `Child` handle and cannot see a status; the `// died on SIGTERM` comment that asserted otherwise is gone. Wire shape: unchanged.
- **A campaign Reject now TAKES EFFECT instead of reporting success it did not achieve — and never leaves a stuck node (#574).** `campaign::confirm_gate`'s `CampaignGateDecision::Reject` arm discarded the `Result` of the inner `actor::confirm_gate` call with `let _ =`. `actor::confirm_gate` refuses unless `session.status == AwaitingHuman`, and the campaign's `node_status` can disagree with the session's status — nothing reconciles the node when the run leaves `AwaitingHuman` by a non-campaign route (answering the run-level gate directly via `Core::confirm_gate(run_id, Approve)` resumes the session to `Executing` and leaves the node `AwaitingHuman`). The outer node guard then passed, the inner session guard bailed, the error was dropped, and the operator was told `Ok(<campaign status>)` while the run kept executing: no `RunCancelled`, child still alive. Merely propagating that error is not the fix: it reports the failure but reconciles nothing, so the node stays `AwaitingHuman` with nothing able to move it — `on_node_awaiting` drops the run's later gates (it gates only a `Running` node), so the run can park forever, never reach `on_run_finished`, and `finalize_if_done` early-returns on `any_waiting` for good. The arm now tries the gate path FIRST (it records the human's answer on the durable prompt row as `Answered{"action":"reject"}`, which a bare cancel would overwrite with `Cancelled`); its status guard bails before any mutation, so a refusal leaves nothing half-applied. On refusal it does what the operator asked and what that arm does anyway — `cancel_run` directly, which carries no gate precondition, kills the tool-child group (#500), and drives the same deferred `CampaignRunFinished` → `on_run_finished` node reconcile. Which path is taken is decided on the session's PRIOR status, never on `cancel_run`'s return value: that call answers `Ok(SessionStatus::Cancelled)` both when it has just cancelled a live run and when the run was ALREADY `Cancelled` (its terminal early-return reports the status and, by design, does not re-emit a terminal event or re-notify the campaign), so the two cases are indistinguishable afterwards and an already-cancelled run would take the live-cancel arm — no reconcile, and an `Ok` claiming a denial that never happened. Every terminal prior status (`Completed`, `Failed`, `Cancelled`) and a missing session row instead reconcile the node THEMSELVES and then error, because none of them will produce a fresh terminal event for the reject to ride on — the same "never a stuck node" rule the launch/resume failure arm in `dispatch` applies. The status match is exhaustive with no wildcard arm, so a new `SessionStatus` variant is a compile error rather than a silent default. Behaviour change for API callers: `ConfirmCampaignGate` with `Reject` now CANCELS a run that has drifted out of `AwaitingHuman` where it previously did nothing, and can return `Err` (with the node reconciled) where it previously returned `Ok`. `denial_gate: auto_reject` is unchanged — it still logs and HOLDS. The underlying node-status drift (the second defect in #574) is NOT fixed here; this makes the drift survivable rather than silent or wedging.

- **Tool child process groups are now killed before `RunCancelled`/`UnitReassigned` are emitted (#500).** When `cancel_run` or `ReassignUnit` fires, the engine now synchronously kills the tool child's process group before the event leaves the actor — that ordering is the guarantee, and it holds on every path. The *manner* of the kill is best-effort, not guaranteed: the actor sends SIGTERM and polls up to 500 ms before SIGKILLing survivors, but the background tool thread owns the `Child` and polls every 50 ms, so it will usually observe the stop predicate first and call `kill_child_tree` — an immediate `killpg(pgid, SIGKILL)` with no grace period. The actor's poll then finds the group already gone and attributes it to SIGTERM. Do not rely on the 500 ms window: in the common case the child is SIGKILLed without it (#576). This closes the window where a cancelled run's deliver script could commit, push, and open a PR under the daemon's token. The `runCancelled` event gains a `toolChildrenKilled: n` field (count of groups killed); `unitReassigned` gains `previousAttemptReaped: bool`. A new `toolResultDiscarded` event fires (with `reason: "cancelled"` or `"superseded"`) when a killed or superseded TOOL attempt's result posts back after the run is already terminal; non-tool units never emit this event. The background tool thread checks the stop predicate in the `Ok(true)` arm of its poll loop so a group killed by the actor is never mistakenly treated as a natural exit; a check before spawn closes the pre-spawn window too. The launch-state invalidation (`tombstone_run` + `advance_launch_seq`) now lives inside `cancel_run` itself so all cancel paths — `campaign::cancel`, `campaign::fail_fast`, human Reject, governance Deny, and `CancelRun` — inherit it uniformly; the tombstone is no longer retired after cancel, so the tool thread always observes `reason: "cancelled"` (never `"superseded"`) on an operator cancel. Campaign dispatch (`campaign::dispatch`) now passes `lifecycle_maps` to `launch_run_inner` and `confirm_gate` so the tool child's pgid is registered from the campaign path, enabling `cancel_run` to reach and kill the group when `cancel_campaign` fires. The four remaining campaign call sites now pass it too — the `denial_gate: auto_reject` answer in `on_node_awaiting`, the operator's `CampaignGateDecision::Reject`, and both `campaign::resume` branches (fresh launch and re-attach) — where they previously passed `&None`, making `cancel_run` take its `None` branch and skip both the kill and the launch-state invalidation. What each pair actually delivers differs, and the distinction matters: the two **resume** sites restore pgid registration, so a later cancel can reach and kill the group; the two **reject** sites deliver only the launch-state invalidation (`tombstone_run` + `advance_launch_seq`), *not* a kill. A run is rejectable only while `AwaitingHuman`, and the engine never holds a registered tool child at a gate — `run_tool_cmd` calls `on_done(pid)` unconditionally when a unit ends, deregistering the pgid — so `toolChildrenKilled` on a reject path is always 0 by construction.

- **Evaluator≠creator guard now refuses for ANY bench source — launcher, ballot, or worker (#560).** The guard in `distribute_units_against_benched` previously checked `benched.iter().any(|b| b.source == "ballot")`, so a distinct seat benched by the launcher health probe or by a worker transcript fell through silently to the `creator_seat` fallback. The comment and CHANGELOG entry for #537 both claimed "Launcher-bench (source ≠ 'ballot') is handled by the existing `park_at_dead_seat_gate` path" — that path is reachable only when distribution returns an error, so it could not catch a silent fallback. The guard is now `!benched.is_empty()`, refusing for all bench sources. The refusal message names the source via the existing `benched_summary` (e.g. `"pi (unusable — launcher)"`). A bench-free roster that is too small is unchanged: when `benched` is empty the condition is false and the `creator_seat` fallback applies as before.

- **core-ts 0.7.30** — 2026-09-21 — npm release carrying the five engine changes since 0.7.29, on
  main tip `8663d4b`. **Council ballot budget now scales with host load (#537).** The per-ballot
  dispatch budget was a fixed 40 s; it is now `base × clamp(max(load1, load5) / ncpu, 1, 5)`, and
  the `TimedOut` message names the derivation. Field shape this fixes: a seat answering in
  40.07–40.81 s against a 40 s budget was benched as dead three times in one night, which then
  routed the evaluator onto the creator's seat. Note it keys on `max(load1, load5)`, not `load1`
  alone — the 5-min average predicted the bench where the 1-min average did not.
  **The load exemption is bounded and testable (#557, #559).** A timed-out seat at factor ≥ 2 is
  exempt from the bench streak, but only `SeatFailureKind::TimedOut` — a `NonZeroExit` is never
  exempted, advancing the streak from its first failure and benching at `bench.threshold` exactly as
  before — and only up to `bench.threshold` consecutive exemptions, after which the
  seat benches anyway. Without that cap, a seat that *hung* on a persistently loaded host would
  never bench and would charge the enlarged budget to every ballot. `RealDispatcher` gains
  `load_source: Arc<dyn LoadSource>` so tests pin the factor; this is the production path, not a
  `#[cfg(test)]` seam. **Operator notes survive a deliver-gate `request_changes` (#549).** The
  re-dispatch injected no `[review — unit N — requested changes]` context item at a deliver gate,
  because the fallback read the evaluator transcript and a tool-executor unit has none — the creator
  never saw the note. The amendment is now stored on the unit at rewind time and injected uncapped;
  the engine trims its own verdict summary instead, and `gateEscalated` carries
  `verdictSummaryTrimmed`. **Write fence re-scoped (#541, #540)** to program-word denial and an
  absolute-path boundary with a ReadOnly post-hoc witness; the command-string scanners are retired.
  **Floor and judge fail closed (#538, #539):** an unclassifiable red base no longer passes, the
  judge is skipped on the creator seat with per-seat reasons, and node:test failure ids are parsed.
  Wire shape: additive only.

- **Council load-induced exemption is now bounded and testable: host-load source is injectable; persistent load no longer exempts a hanging seat forever (#557, #559).** Two defects fixed in `dispatch.rs`. (1) **Injectable load source (#557):** `RealDispatcher` gains a `load_source: Arc<dyn LoadSource>` field (defaulting to `RealLoadSource`, which calls `host_load_ballot()`). `dispatch_prompt_timed` now reads load through `self.load_source.host_load()` instead of calling `host_load_ballot()` directly. Tests pin the factor by constructing `RealDispatcher { load_source: Arc::new(FixedLoadSource { load1, load5, cpus }), ..RealDispatcher::default() }`; `FixedLoadSource` is a `#[cfg(test)]` implementation of the same trait. No env-var backdoor; the seam is in production code and exercisable without a compiler flag. (2) **Bounded exemptions (#559):** the load-induced early return in `record_seat_outcome` was unconditional for any `Healthy` seat — a host persistently at load ≥ 2× ncpu with a hanging seat charged its full (scaled) budget to every ballot indefinitely. The exemption counter `load_exemptions: u32` is now stored on `SeatHealth::Healthy`; each load-induced timeout increments it and returns early only while `load_exemptions < bench.threshold` (default 2). When the cap is reached the seat is benched directly (same path as a normal consecutive-failure bench). A load-induced exemption carries `consecutive_failures` unchanged (does not reset it to zero), so real-failure streaks are preserved across load events and the seat still benches when the combined streak reaches the threshold. A successful vote resets the counter to zero. Non-load-induced failures reset it to zero and still advance `consecutive_failures` normally. `SeatHealth::Healthy { load_exemptions }` preserves `#[derive(Copy)]` — `u32` is `Copy`. The `bench.threshold` knob (env `WICKED_COUNCIL_SEAT_BENCH_THRESHOLD`, default 2) governs both the normal bench streak and the load-exemption cap so the two policies scale together.

- **Council ballot budget scales with host load; a slow seat is not a dead seat; evaluator≠creator survives a benched voter (#537).** Three defects fixed. (1) **Budget scaling:** `dispatch_prompt_timed` now computes `factor = clamp(max(load1, load5) / ncpu, 1, 5)` via inline `getloadavg` FFI (no libc dep) and scales the base 40 s ballot timeout to `base × factor`. On S8 (run 0a00ccaa: load1=10.94, load5=15.6, ncpu=14) this yields a 44.6 s budget that seats pi's 40.8 s answer; on S6 (run f39247be) the same shape yields 44.5 s and seats pi's 40.07–40.81 s answers. The `TimedOut` error message now appends `(base × factor, N-min load M / K cpus)` when the factor exceeds 1. (2) **Load-induced bench protection:** a seat whose timeout fires at factor ≥ 2 does not count toward the consecutive-failure bench streak — `record_seat_outcome` returns early for `Healthy` seats under load. Probation is unchanged: the probationary ballot is the readiness contract and load cannot waive it. Genuine timeouts at ratio < 2 still bench normally. (3) **Fail-closed evaluator≠creator (ballot source only):** when a ballot-benched seat empties the evaluator pool, `distribute_units_against_benched` now returns `NoEligibleSeat` instead of silently falling back to the creator seat — a compromised seat must not self-grade its own work. Launcher-bench (source ≠ "ballot") and bench-free small rosters were unchanged at this commit; the full fix covering all bench sources landed in #560. The `PauseReason::RunLevel` gate prompt now names benched seats and the live-vs-configured count so operators understand why human approval was needed.

- **Creator re-dispatch on `request_changes`: operator note now injected at every gate including deliver; full amendment uncapped; `verdictSummaryTrimmed` on `gateEscalated` (#549).** The primary defect: in a wicked-crew governed run, a `request_changes` decision at a **deliver** gate re-dispatched the creator but injected **no** `[review — unit N — requested changes]` context item — the creator never saw the operator's note. The prior fallback read the evaluator's transcript, which for a deliver (tool-executor) unit is empty, so `output.is_empty()` was true and nothing was injected. The same path applied to escalation and run_level gates; all three reach the single `confirm_gate` RequestChanges arm and the single `rewind_to_creator` call site (`src/actor.rs`), so every gate kind is repaired by the same change. The amendment (evaluator findings + operator note) is now stored as `rework_amendment` on `WorkUnit` at rewind time and injected at dispatch from that field — no cap. The unit description carries a bounded marker (≤ `REWORK_MARKER_MAX` chars) BY DESIGN; the full note travels as the injected `[review — unit N — requested changes]` context item, not in the description (FIX-RC2 acceptance amendment, 2026-09-19 22:20Z). Pre-#549 units without the stored field fall back to the old `tail_chars(4096)` path. The evaluator's `findings` field (used for `verdictSummary` in `gateEscalated`) continues to be capped at `EVALUATOR_FINDINGS_CAP` chars; `gateEscalated` now carries `verdictSummaryTrimmed: boolean` (`true` when the cap fired). `UnitDenial` gains `findingsTrimmed: bool` (wire: skipped when false, matches `skip_serializing_if`). `unitContextInjected`'s `outputBytes` per item reflects the full amendment byte length.

- **Repo-checks floor: `unclassified_red_base` classification for zero-ID failures on both sides; node:test TAP and SPEC-reporter parsers (#538).** When the head check exits non-zero and zero failure identifiers are parsed on BOTH head and base (unknown runner output, e.g. node:test without TAP), the floor previously classified as `floor_env_mismatch` (same exit code) or `regression` (different). Neither is correct: without identifiers the failures cannot be compared. The new `unclassified_red_base` classification always denies (fail-closed) and produces an explicit denial note. A node:test / TAP parser for `not ok N - name` lines is added so installer-style repos running node:test get parseable failure identifiers. `# Subtest:` lines are intentionally excluded (they appear for passing subtests too). A node:test SPEC-reporter arm (Node ≥ 23) is also added: `✖ name (Nms)` lines are parsed as failure identifiers using the numeric timing suffix `(Nms)` / `(N.Ns)` as the discriminator — the `✖ failing tests:` summary line and eslint `✖ N problems` lines have no numeric-only timing and are correctly excluded. Indented `  ✖ …` lines from nested suites are handled by the pre-existing `trim_start()`. The existing `floor_env_mismatch` path is unchanged for the `(false, false)` arm where both sides have identifiers that match exactly.

- **Validator: skip agent judge when no identity-distinct seat is available; gate default-floor judge on pinned skip; per-seat eligibility reasons (#539).** Two callers — the pinned-validator inline path in `cli_runner` and `gate_phase` — unconditionally called `agent_validate`, which falls back to the single default runner (the deterministic validator's own seat) when no distinct seat exists. For a claude creator this is a self-grade: the same seat that wrote the work judges it as distinct. Both callers now pre-check `distinct_judge_available` (F-7R2-005) before calling the judge; when no distinct seat is found, the judge is skipped, `judge_skipped` is set with the eligibility reason, and the deterministic verdict carries the fold. The `GateEvaluated` wire shape gains `agentVerdict: "skipped"` (replacing `null`) and `judgeDistinct: false` when the judge was skipped, so consumers can distinguish "no judge wanted" from "judge wanted but skipped for eligibility". A fall-through bug is also fixed: when the pinned-validator path sets `judge_skipped` (no distinct seat), the `default_floor_applies` arm was not guarded on `judge_skipped.is_none()` — the default judge would still run on a seat that IS distinct for the looser default exclusion (`excluded=[creator]` only), producing `agentVerdict:pass` AND `judgeSkippedReason` on the wire simultaneously. The default-floor arm is now gated on `judge_skipped.is_none()`. The judge-skip reason now names each seat's per-seat eligibility outcome (`excluded (creator)`, `excluded (validator author)`, `excluded (creator = validator author)`, `unusable (empty invocation)`) instead of a flat "eligible roster" list — an unusable seat (empty `headless_invocation`) no longer appears as eligible. The bus path (evaluator daemon) is unaffected — it enforces evaluator≠creator independently.

- **Gate hook: INDEPENDENT REVIEW defects fixed; command-string scanners retired (#542, #548).**
  (1) **Windows path detection (CI red):** production path judgement is `path_policy.rs`
  `Path::new(tok).is_absolute()` — covers Windows drive letters (`C:\…`), `\\?\` long paths,
  and UNC forms on all platforms; `:` removed from the split delimiter so drive letters survive
  tokenisation. `is_abs_path_token` is a `#[cfg(test)]` validator that exercises the same logic
  in tests only.
  (2) **Witness ignore rules:** `collect_dir_entries_for_witness` uses `git ls-files
  --cached --others --exclude-standard` for git roots (excludes `target/`, `node_modules/`,
  etc.); raw-walk fallback skips `.git/`. Build side-effects of allowed calls no longer appear
  as escapes.
  (3) **Code-string scan over-deny (FATAL):** (a) URL authority tokens (`//host`) are no longer
  flagged after removing `:` from the split; (b) the raw token scan in the shell `Inline` arm
  is removed — `unwrap_program` already rescans the inner command. **Former items 3c and 4
  retired:** `code_string_has_write_shape`-gated interpreter-literal scanning and
  `extract_heredoc_bodies` heredoc-body rescanning are removed — both caused false denials of
  legitimate in-tree writes (README body with `> ` in plain text, Rust generics containing
  `>>`, python heredocs referencing `/etc/hosts` in comments, etc.). A Creator-posture unit
  writing outside its tree through a quoted interpreter string or heredoc body is neither blocked
  pre-call nor detected by the post-hoc witness — the witness runs only for ReadOnly units and
  fingerprints only the unit's own write roots; that gap is wicked-core#548 (OS-level read-only
  mounts).
  (4) **`sed -i` and `rm` modelled:** `collect_bash_write_targets` has `sed` (in-place only:
  `-i`, `-i<suffix>`, `--in-place`) and `rm` (every non-flag, non-fd-dup arg) arms.
  (5) **`git -c k=v` bypass closed:** all three parse sites skip the value of
  `-c`/`--config`/`-C`/`--git-dir`/`--work-tree` so `git -c user.name=x commit -m y` is
  denied under ReadOnly and `git -c user.name=x status` is admitted.

- **Gate hook: witness collector kind recorded in sidecar; bare and pipe-fed interpreters denied
  under ReadOnly (#541 revision).** `WitnessSnapshot` now records `CollectorKind` (`git_ls_files`
  or `raw_walk`); when the collector changes between a stored snapshot and the current scan (e.g.
  `.git` becomes unavailable), the gate re-snapshots and admits instead of diffing — no false deny
  when no file changed. Bare interpreter invocations with no args (`bash`, `python3`) and pipe-fed
  forms (`echo 'touch x' | bash`, `echo 'x' | python3`, `echo 'touch x' | sh`) are now denied by
  `opaque_interpreter_denial` under ReadOnly — the vacuous-truth exemption (`[].all(_)`) that
  would have admitted these is removed.

- **Gate hook: ReadOnly write fence for `touch`, inline interpreters, and post-hoc witness
  (#541 re-scoped, #548).** `touch` is modelled in `collect_bash_write_targets` (every non-flag
  argument is a write target, matching the `mkdir` pattern). Fd-dup tokens (`2>&1`, `>&2`) in
  `touch`/`mkdir` argument lists are no longer treated as write targets. Inline interpreter
  programs (`python3 -c`, `node -e`, `perl -e`, `ruby -e`, heredoc stdin, etc.) and shells
  (`sh`, `bash`, `zsh`, `dash`) invoked without `-c` are denied by `opaque_interpreter_denial`
  **by program word** when the write posture is ReadOnly — no argument parsing or code-string
  analysis; the pre-call fence is purely structural. Explicit write programs (`sed -i`, `rm`,
  `truncate`, `patch`, `ln`, `git commit/apply/checkout/stash/reset`) are denied by program word
  under ReadOnly. `bash_cd_escape_targets` fires when the command contains a write-capable program
  even without a resolvable target. A Creator-posture unit writing outside its tree through a
  quoted interpreter string or heredoc is neither blocked pre-call nor detected by the post-hoc
  witness — the witness runs only for ReadOnly units and fingerprints only the unit's own write
  roots; that gap is wicked-core#548 (OS-level read-only mounts). The post-hoc witness stores a
  `WitnessSnapshot` (write roots minus notes root, plus full entry list) so mismatch reports name
  the changed paths; runs on both carriers; a unit-end catch in `fold_input_denial` detects
  last-call writes; typed `witness-deny:` claim prefix. A changed fingerprint fails the unit with
  a typed event.

- **Gate hook: close worktree boundary misses for `git -C <other-path>` and `cd <other-path> &&
  <write>` (#540).** `collect_bash_write_targets` now has a `git` arm: for write subcommands (any
  verb absent from the `GIT_READ_VERBS` allowlist), the path arguments of every `-C` flag are
  extracted and checked against the unit's write roots. `--git-dir=`/`--work-tree=` flags are now
  also extracted as write roots for non-read git verbs. `branch`, `tag`, `notes`, and `hash-object`
  are removed from `GIT_READ_VERBS` (they can write). A new `ln` arm treats the last non-flag
  argument as a write target. `bash_cd_escape_targets` extracts `cd` destinations from commands
  that contain resolvable write operations and checks them against `AllowedRoots.write`; it also
  fires when the command contains a write-capable program even without a resolvable target; bare
  `cd` commands with no following write are left to the install fence. A Creator-posture unit
  writing outside its tree through a `cd` combined with a quoted interpreter string (no
  statically resolvable target) is neither blocked pre-call nor detected by the post-hoc witness
  — the witness runs only for ReadOnly units and fingerprints only the unit's own write roots;
  that gap is wicked-core#548 (OS-level read-only mounts).

- **Build fix: collapse the duplicate `"tool_call"` arm in the ACP `sessionUpdate` handler (#524 × #525 unreachable-pattern collision; main red at `-D warnings`).** #525 (L5) added `"tool_call" => { *answer_from = … }` and #524 (L4) added `"tool_call" | "tool_call_update" => { … }`; composed on main the first shadows the second, so `-D unreachable-patterns` failed the lib compile on all three OS legs. The two arms are merged into one — `*answer_from` still advances on `tool_call` only (never on an update frame, exactly as #525 shipped) and #524's failed-tool-call recording and update-frame `locations` collection run unchanged. No behaviour change.

- **Chat seats are handed the skills a unit gets; the turn budget is named; `chatReply.usage`; the
  chat boundary reads the seat's store pin (DES-L5 wave 1 "chat first", journey P6; core #487 +
  crew #563 core half, core #412 chat half, F-RC1-110/113/116).** `chat_ensure` handed every seat
  `SkillsDelivery::None` ("a chat is not a run unit"), so `launcher_env` set no `WICKED_GARDEN_ROOT`
  and no PATH prefix — garden's `wicked-garden-mem` / `-search` and the read-only estate shim were
  unreachable on every chat seat even with garden installed (P6: claude evicted twice with 0 estate
  calls). Now the SAME delivery a unit on that CLI gets — `resolve_ladder()` + `fence_admit`
  (inlined from `admit_turn`'s fresh arm; two `pub(crate)` words in `skills_snapshot.rs`), the
  `WorkerCli` off the ONE `acp_launch_facts` registry read — is handed on `session/new`, pinned to
  the process (`proc.skills`, core#396 parity) and logged (`chat <id> seat <cli> handed skills gen
  <gen> <hash>`); a seat with NOTHING deliverable is refused at open with the remedy ("install
  wicked-garden or publish a snapshot (System → Skills), then open the chat again"), scoped AND
  unscoped chats alike — fail loud, never a silent skill-less seat (BC-32 / R14). The per-turn
  budget `WICKED_CHAT_TURN_SECS` defaults 300 → **600 s** (env-only; a HYPOTHESIS re-derived from
  the P6 re-run's per-turn durations — BC-34 / R16) and a turn cut at it now says so first:
  `seat '<cli>' exceeded the <N> s turn budget (WICKED_CHAT_TURN_SECS) and was released — target it
  on your next message to re-seat it. Partial reply before the cut: …` (was `turn ended TimedOut:
  …`); other statuses keep their text. `chat_turn` returns `ChatTurnReply { text, usage }` and
  `CoreEvent::ChatReply` gains `usage: Option<Usage>` — wire `usage: {inputTokens, outputTokens,
  cacheReadTokens, cacheCreationTokens, costUsd} | null` (`null` on pi/agy, which emit none;
  additive). `chat_boundary.estate_store_pinned` was hard-coded `false` (argv `--db` required on
  every shim call); it now reads `estate_store_pinned_for_child() || scope.code_graph_db.is_some()`
  — the unit boundary's rule plus the scope's graph, which PR-⑦ sets on the child as
  `WICKED_ESTATE_DB` — and `chat_boundary_result` judges through `boundary_denial_tracked` with it
  (BC-36 / R16c). Tests: the chat-seat scope test pins a published fixture and asserts
  `WICKED_GARDEN_ROOT`, the bound snapshot and the reply's usage; nothing-deliverable refusal;
  budget-eviction text with the partial kept; boundary pin with a `--readonly` shim call admitted
  only when bound; `acp_launch_facts` couples all three identities; core-ts `chatReply` key set
  gains `usage`.

### Fixed
- **Governed containment: Bash writes are judged under a fenced posture; the notes root is admitted
  on both carriers; `mkdir` is a write target; the guard unstages after its restore; phase-scope
  denies name the tool and surface as `workerToolCallDenied` (DES-L4 PR-②, D-12; core #483,
  F-RC1-080, F-RC1-092, F-RC1-074).** The phase-scope fence saw only `Write`/`Edit`/`NotebookEdit`,
  so a read-only evaluator's `cat > notes.md <<EOF`, `| tee build.log` or `mkdir evidence/` walked
  through it and tripped the worktree guard (the unit died); at the same time the fence refused the
  very notes root the engine minted for that unit. Now `phase_scope_denial` judges `Bash` by its
  write targets (`bash_write_targets`, which gains `mkdir`) with the SAME admission a path-bearing
  tool gets — `write_posture::admitted_roots` = the evaluator's notes root under read-only, the
  creator's extras under deliverable-roots — armed on `WICKED_DELIVERABLE_ROOTS` for the hook and
  held in-process by the ACP fence (`judge` admits the notes root; the ACP unit prompt names it with
  the wrapped carrier's sentence). Pre-build phases' Bash writes to non-documentation paths are
  refused (advisory); `mkdir` outside the boundary is unit-FATAL like a redirect outside. The three
  fence appenders (phase-scope / infra / remote-write) now write their tool-call annotation in the
  same buffer, so a replayed record never reads `(unknown)`, and the fold discloses phase-scope
  refusals as `workerToolCallDenied{tool, command}` (the granted `pipeline.rs` arm). After a guard
  restore `git reset -q` returns the index to HEAD, so the creator's files read `??`/` M` — not
  staged `A` — and pass deliver's untracked classifier like a never-restored tree.
- **The CLI-registered estate MCP hand-off is DELETED on both carriers, units and chats (D-7, DES-L4
  PR-⑦; F-084 = F-RC1-045/086/113 product half, F-RC1-048 C1, core #485/#486).** The wrapped carrier
  wrote a per-unit `--mcp-config` file (`wicked-estate-mcp --db <graph> --readonly`) and allow-listed
  `mcp__wicked-estate`; the ACP carrier advertised the same server on `session/new` — a SECOND
  grounding transport that only claude had, that an org-managed MCP allowlist silently dropped
  (ungrounding the worker without a trace), and that put the graph's `--db` path in a worker-readable
  file. Both are gone: `mcpServers` is always `[]`, `permissions.allow` is `[]`, no config file, no
  argv flag (`repo_estate_mcp_parts` / `resolve_estate_mcp_exe` deleted). Grounding is the estate
  SHIM garden's skills run on every seat: the graph pin moves to `WICKED_ESTATE_DB` on the child
  (the ACP carrier now sets it like the wrapped `arm_worker_estate_channel`), and the read-only
  default moves from the server's `--readonly` flag to garden's existing `WICKED_ESTATE_READONLY=1`
  on EVERY worker child — so the shim spawns `wicked-estate-mcp --readonly` by default, while the
  estate fence keeps auditing the `--readonly` token and the store pin on each call. The ACP
  boundary's `estate_store_pinned` counts the child's `WICKED_ESTATE_DB` too. Provenance
  (`WICKED_RUN_*`) reaches the shim's MCP through the worker env (R12), no longer through a server
  `env` block.
- **Governed grounding recognises the `wicked-garden` launcher + more shim spellings (#463 §7.3,
  #474); Evaluator prompts carry the engine-owned VERDICT line (L1↔L4 contract).** The estate fence
  classified the shim only when it was spawned as a python/sh script; garden's own launcher —
  `wicked-garden run|python <script>`, directly or via `node <…/wicked-garden.mjs>` / `npx` — fell
  through to ALLOW with no `--readonly`/store-pin check. `executed_estate_shim` now looks through the
  launcher's mandatory `run`/`python` verb, and `script_path` collapses `//` and strips leading
  `./`, and a `mem` backend run by basename after a `cd scripts` is recognised by its module stem —
  so all three spellings are held to the same read-only + pinned-store rule. Separately, the
  engine now appends one pinned 159-byte `EVALUATOR_VERDICT_CONVENTION` line to every Evaluator-role
  work unit's prompt (all `SkillForm`s, both carriers; never to a creator, neutral, tool-command, or
  engine-internal unit), so a seat whose garden skill text is not loaded still emits the verdict
  shape the acceptance fold parses.
- **Every seat with a published generation is handed the launcher (`SkillsDelivery::LauncherOnly`,
  D1 / DES-L4 PR-⑤).** A seat with no skills lever — codex under the inherit-operator-config hatch,
  copilot with no view, or a CLI with no lever at all (agy) — was handed `SkillsDelivery::None`, so
  it got no `WICKED_GARDEN_ROOT` / `PATH` prefix and `wicked-garden run …` (the estate shim) was
  unreachable there. Those three sites now return `LauncherOnly(root)`: the launcher env reaches
  every seat that has a published root. A LIVE-CACHE root on a non-Claude seat still hands NOTHING
  (deliberate — no publish-time verdict). `skillsSnapshotHanded` keeps meaning "a lever was handed"
  via the new `delivers_skills()` (false for `None` and `LauncherOnly`); `LauncherOnly` is internal
  (`pub(crate)`, no serde) — no wire/d.ts change.
- **Run markers on every worker's own environment (R12, DES-L4 PR-③).** `WICKED_RUN_ID` /
  `WICKED_RUN_UNIT` / `WICKED_RUN_AGENT` — the pairs `estate_provenance_env` already produced — were
  handed ONLY to the estate MCP (the wrapped `--mcp-config` env object, the ACP `session/new` env
  array); neither worker `Command` carried them, so garden's estate shim, spawned from the worker's
  Bash, could not detect governed mode marker-first and a shim-submitted proposal had no provenance
  to inherit. Both carriers now stamp the three markers on the worker `Command` itself through one
  shared `stamp_run_markers`, after `hardened()` (which strips none of them), for every unit
  governed or not; a chat passes an empty slice and stays unmarked.
- **Governance Bash scan sees through one wrapper level (core #475).** `bash_write_targets` (the
  FINDING-045 write fence) and `classify_estate_command` (the estate allowlist) matched only a bare
  program word: `sh -lc 'echo x > src/y'`, `exec tee src/y`, `xargs tee src/y`, `nice`/`timeout`
  wrappers and a QUOTED program word (`"cp" a src/y`) all matched nothing. Both consumers now share
  `unwrap_program`: a fixed seven-word table (`sh`/`bash`/`zsh`/`dash` with a flag cluster ending in
  `c` → the string is rescanned as its own command line; `exec`; `xargs [flags]`; `env [flags]
  [NAME=val]…`; `nice [-n N]`; `timeout [flags] <duration>`) plus one quoting rule (one layer of
  quotes off the program word before the basename match). ONE level only — a nested `-c`, inline
  interpreters (`python3 -c`, `node -e`, `perl -e`), `$(…)`/`$VAR`, `sed -i`, `git apply`,
  `rm`/`touch` and a renamed binary remain the documented literal-scan limits (the list is now
  complete in the classifier's doc); the OS sandbox stays the only hermetic layer.
- **Estate grounding allowlist — read-only estate reads are allowed in governed units, writes stay
  denied, every estate deny names the tool and the command (DES-GROUNDING-001 §7, issue #463 items
  1 + 2, F-RC1-046 / F-RC1-047).** The governance gate denied every `wicked-estate` /
  `wicked-estate-mcp` invocation from Bash as unit-FATAL whatever the subcommand — a finished
  `recon` unit that ran `wicked-estate stats` died as `sessionFailed` with no route back — while
  the estate stdio shim garden's skills actually run (`sh …/_python.sh …/scripts/mem/estate_memory.py`)
  was invisible to the binary-name scan. `bash_denied_estate_indexer` is replaced by
  `classify_estate_command`, a per-command allowlist: the read-only CLI subcommands (`query`,
  `blast-radius`, `rank`, `stats`, `source`, `semantic`, `cross-graph`, `subscribe`, `clusters`
  without `--annotate`) are **allowed**; the write subcommands (`index`, `scip`, `tfstate`,
  `import-telemetry`, `compact`, `watch`, `clusters --annotate`) and any unrecognised verb are
  **denied** fail-closed. `wicked-estate-mcp` and garden's shim / `mem` backends — recognised by
  the script in executing position, through `python*` / `py` / `sh` / `_python.sh` / `python -m`
  — are allowed only with **both** `--readonly` **and** a pinned store (`--db <path>`, a leading
  `WICKED_ESTATE_DB=` / `WICKED_HOME=` / `WICKED_MEMORY_DB=` assignment, or those variables in the
  worker environment — a parameter of the judgement on both carriers:
  `BoundaryCtx.estate_store_pinned` on ACP, the hook's own environment on the wrapped path). A
  denied estate command is a real decision record on both arms: the tool annotation rides with
  the claim (no `(unknown)`), the command at `obligations[1]`, the reason naming the segment and
  why (write verb / unknown verb / no `--readonly` / no pin) plus the remedy. On a unit whose
  posture fences writes (recon / pre-build) the deny is **advisory** (`estate-deny:`): the seat
  continues with the remedy and the fold emits `workerToolCallDenied` — its `carrier` now read
  back off the armed marker (`write_armed_marker_for`, written by both carriers) instead of an
  assumed `wrapped_cli`. On a code-executing unit it stays **fatal** (`boundary-deny:`; the unit
  is denied as before, now with the tool named). `proposal.submit` through the `--readonly` shim
  stays allowed. The shim rule is inert until wicked-garden #1130 spells `--readonly` on the
  backend argv; item 3 (a denied recon command opens a gate, never `sessionFailed`) is tracked
  with core#464.

### Added
- **Each `wicked-core-ts` platform package carries the standalone `wicked-core` hook binary,
  stripped, thin-LTO, stamped with the engine semver it was built from (core#405, F-009, F-SMOKE-006
  — FIX-IT-ALL L10-9, register BC-68).** The per-tool-call governance hook binary was published
  NOWHERE: crew located it in a home-dir install (`<home>/.local/bin`, `<home>/.cargo/bin`, a dev
  path, PATH) — the stale-copy class the operator hit when a symlink there pointed at an old build —
  and the installer registry lacked it. `napi-release.yml` now (build job, per target) asserts the
  root `Cargo.lock` and `crates/wicked-core-ts/Cargo.lock` pin the same `wicked-estate*` versions
  (two lockfiles, one tree — the binary and the addon must embed the same estate), builds
  `--bin wicked-core` for the same triple with `--config profile.release.strip=true --config
  'profile.release.lto="thin"'` (the root crate declares neither; unstripped it measured 19.2 MB
  against a 14.3 MB platform package) and uploads it beside the `.node` under a per-target name;
  (publish job) moves each binary into its platform package as `wicked-core[.exe]`, `chmod +x`,
  appends it to `files[]` and stamps `wickedCoreVersion` = the ROOT crate's semver — the value the
  addon's gate compares against the binary's `--version` (`our_semver = env!("CARGO_PKG_VERSION")`,
  the root crate's, not this package's) — so `<pkg>/wicked-core --version == wickedCoreVersion ==
  GET /diagnostics.engineBinaries.wicked-core` from one tree at the tag. The root crate version is
  NOT bumped to core-ts's. Crew's locator prefers the bundled binary in a follow-up (crew half;
  `WICKED_CORE_EXE` still wins). **Merge before the `core-ts-v0.7.26` tag; rehearse the size on a
  `workflow_dispatch` of a branch first (every leg builds, nothing publishes) — the measured delta
  fills register L10-e.**
- **The creator owes the repo-checks floor too; a timeout is not a failure; a base failure is
  not a regression (core#467, core#469, F-RC2-009 — hardening train S4a).** On 2026-09-13 a `fix`
  worker left a tree failing `npm run typecheck` (exit 2) and `npm run lint` (exit 1), wrote
  "pre-existing typecheck error" although `main` was clean, and was judged PASS on "left a
  change"; the red tree reached the read-only evaluator, which fixed it in place, tripped the
  worktree guard, and the run was lost at an escalation gate with no route back (F-RC1-070/071).
  The same day a correct crew fix passed typecheck and lint and was DENIED because the full
  `npm test` exceeded the fixed 1200 s bound under host load (F-RC2-050), and a verify floor
  reported 27 `cargo test` failures that pass on the run base outside its sandbox (F-RC2-009).
  **Behaviour change — the `bug`/`feature` `fix` phase (every def phase with `executes_code` and
  `role: creator`) is now floored** (`plan_from_def` sets `default_floor` regardless of a later
  `verified_evidence` phase): provision + typecheck + lint + tests run at the END of the
  creator's phase in its worktree (`repo_checks::FloorStage::Creator`), and a red floor denies
  the creator's unit with the check tails on the record — the run pauses at the escalation gate
  ON the creator (core#464, class `floor_failed`; retry / cancel) one phase earlier than before,
  instead of at the evaluator's guard escalation; the rework route (re-dispatch the creator with
  the tails) is S4b. What the
  floor reports changed with it: every check carries `outcome: passed | failed | timed_out |
  could_not_run`, the effective bound it ran under (`bound_s`, `bound_note`) and, when it
  failed, a BASELINE DIFF — the same check run once per run on the run base (the run base commit
  recorded on the unit at dispatch — never a HEAD a creator may have moved by committing — exported
  through the pinned git dir into the checks' scratch for the base check only, then removed; cached
  by base sha + check name; `baseline_diff: false` opts out) with failure identifiers streamed off the
  runner's output (cargo, vitest/jest, tsc, pytest, go, eslint stylish): failures the base
  shares are `pre_existing_in_sandbox`, identical base/head failure sets a `floor_env_mismatch`
  (the floor's env is recorded on the verdict — `env`; the sandbox itself is unchanged), and
  only head-only `regression`s deny. A check that hit its bound is `timed_out` and the unit is
  denied under the NEW source `repo_checks_timeout` (never `repo_checks`), worded as "did not
  FINISH" with the remedies; the bound is `base × clamp(load1/ncpu, 1, 3)`. Per-repo
  `.wicked/checks.json` (`typecheck`, `lint`, `test`, `test_targeted` with `{files}`/`{base}`,
  `timeout_s`, `full`, `baseline_diff`; fail-closed on a malformed file): the floor prefers
  `test_targeted` at the creator always and at verify unless `full: true`. A creator transcript
  claiming a failure is pre-existing is judged against the diff (`claim: claim_rejected |
  claim_confirmed | unverified`). Wire (all additive): `repoChecksEvaluated` gains `outcome`,
  `floor: creator | verify`, `claim`, `env`; each `checks[]` entry gains `outcome`, `boundS`,
  `boundNote`, `failureIds`, `classification`, `preExisting`, `regressions`, `base`. Gate
  ACTIONS on these classifications (re-dispatch the creator with the tails, extend / targeted /
  accept on a timeout, accept an evaluator suggestion) are S4b. Design: `.product/DES-FLOOR-001`.
- **Role-keyed BASE skill directive on every unit (core#468).** The engine handed a unit exactly
  one skill directive, built from its phase's `skill_ref`; nothing could force a discipline skill
  on EVERY unit. `WorkflowDef.base_skill_ref: Option<String>` (drop-in JSON field, serde-default,
  absent on the wire when unset) — with the engine-config default `WICKED_BASE_SKILL_REF` (the
  def's field wins; the def's `""` is an explicit opt-out) — now lands on every AGENT unit of the
  plan as `WorkUnit.base_skill_ref` (`plan::apply_base_skill`; never on a Tool unit), and the
  prompt builder LEADS with one short, role-keyed directive before the phase directive:
  `Invoke your skill "<base>" (via the Skill tool) and follow its §<role> section; then: …`
  (`§creator` | `§evaluator` | `§neutral` from the unit's `PhaseRole`), spelled per CLI exactly as
  the phase directive is (core#396 forms; `execute_wrapped::base_skill_directive`) and held to
  `BASE_SKILL_DIRECTIVE_MAX` = 120 bytes so a pty-routed unit keeps its task-text budget (the
  skill text lives in the snapshot). Engine-internal judge/triage prompts carry none. GATED AT
  INTAKE: `skills_snapshot::admit_base_skill` requires the skill to EXIST in the resolved skills
  root before anything is planned — on the actor's synchronous launch path (a caller gets an
  `Err` naming the skill with NO session persisted) and in `pre_distribute` — as
  `SkillsError::BaseSkillRefused { skill, cause }` ("refused at intake, before any unit was
  planned"), and again plan-wide at every launch (it rides `StepInput::required_skills`). It is
  EXISTENCE-only by design: it never joins the seat half of `RequiredRefs`, so a `portable: false`
  base skill neither refuses a non-Claude seat nor collapses routing onto claude
  (`distribute::seat_candidates` reads `skill_ref` alone — pinned by a test with a non-portable
  fixture base skill). Wire: `unitDispatched` gains `baseSkill: {name, role} | null` (additive,
  emitted unconditionally; the handed generation is the same unit's `skillsSnapshotHanded.gen`).
  Default OFF in the engine (no def field, no env) — wicked-crew turns it on with
  `wicked-garden-governed-worker` (crew#554).
- **State-home fence: unregistered entries are a configuration error, refused at intake (core#411,
  wicked-crew#497; acceptance findings F-RC1-011, F-RC2-020, F-032/F-033).** The worker Read fence
  fails closed BY NAME on a state-home entry its static registry (`tests/fixtures/state-home-subtrees.json`,
  embedded by `state_home.rs`) does not classify — right, but it fired at the run's FIRST WORKER
  launch, after a planning council and the intake gate, as a failed unit the failure-triage judge
  labelled "triage judge errored" and escalated with an "Approve to retry" that could only fail
  again, while the daemon booted green. Twice in one day that shape cost every governed run on a
  host: the acceptance rig's `WICKED_WORKFLOWS_DIR=<state home>/workflows` and a
  `skills.fixture-debris-…` directory left in the operator's live state home. The message also cited
  a repository test-fixture path and asked the operator to "register it in core AND crew". Now:
  (1) `state_home::survey` lists EVERY unregistered entry at once (the fence stops at the first —
  removing `interactive` only moved the rig's refusal to `workflows`); (2) `Core::launch_run`
  runs the INTAKE fence in its synchronous fast path and refuses with a TYPED, downcastable
  `StateHomeConfigError { var, snapshot, state_home, unregistered: [{name, path, level}], remedy }`
  — no session persisted, nothing planned, no council, no judge; (3) `preflight_state_home(snapshot,
  db_path)` (core-ts `Core.preflightStateHome(snapshotPath, dbPath)`, a static resolving to JSON
  `{stateHome, derivedFrom, unregistered, refusesLaunches, error, remedy}`) is the boot-time call
  crew's `serve` makes so the daemon reports the blocker before anyone launches; (4) every
  refusal — intake and the launch-time fence that stays as the last line — is worded in operator
  terms (the entry, the state home, the variable, what to do) and none cites a fixture path;
  (5) the registry gains the three entries an OPERATOR variable can place under the state home —
  `workflows` (`WICKED_WORKFLOWS_DIR`), `steering-inbox` (`WICKED_STEERING_INBOX_DIR`),
  `interactive` (`WICKED_INTERACTIVE_ROOT`) — each carrying an `env` field, so a pre-existing
  placement is fenced (denied) rather than refusing every launch; crew refuses to boot with such a
  variable pointed inside the state home (wicked-crew#497). Debris is deliberately NOT patterned: a
  quarantine-by-rename inside the state home is what the fence must refuse. **Behaviour change:** a
  launch whose handed snapshot derives a state home with an unregistered entry now fails at intake
  with the configuration error instead of at unit 1 with a worker error; kind mismatches, an
  unset/empty/unresolvable/shapeless `WICKED_SKILLS_SNAPSHOT` keep their launch-time admission
  unchanged. Tests: `tests/state_home_intake.rs` (real `Core`: refused synchronously + typed + no
  session/event/worker; the same tree with the three env-placed names admitted), `state_home.rs`
  unit tests (survey lists all levels; wording has no fixture path; preflight `refusesLaunches`
  only for a handed snapshot; registry classifies the new names, not debris).
- **Deliver gate (acceptance finding F-E2E-030).** Run `0ab5ccb8` launched under the studio
  composer's default posture (`humanConfirm: before:1`): the intake gate was the only human gate,
  verify passed, and the crew-composed `deliver` Tool unit pushed `wicked/<run>` and opened the PR
  unattended, under whatever `gh` account the daemon held. The ENGINE now gates the deliver unit:
  `should_pause` pauses before a Tool unit whose phase id is `deliver` (`deliver_lift::is_deliver_unit`,
  the same recognition the lift uses) whatever the run-level `human_confirm` says, with a prompt
  that names the push (branch, repository, "under the gh account active in the daemon's
  environment — pin it now if it must differ"). The one opt-out is EXPLICIT and non-default:
  `LaunchSpec.auto_deliver: bool` / core-ts `LaunchOptions.autoDeliver?: boolean` (absent ⇒ `false`
  ⇒ gated), persisted as `AgentSession.auto_deliver` (serde-default, additive on the run DTO) so a
  resume re-arms the same posture. `human_confirm: none` is NOT an opt-out (FINDING-019/023: it is
  also the enum default and the typo fallback). A def gate on the preceding phase still fires as
  before; the deliver gate is judged first so its prompt is the one shown. Behaviour change for
  the non-daemon launchers — the `wicked-core` CLI, the bus bridge and campaign nodes — whose runs
  compose a deliver phase: they now park `awaiting_human` before it, and expose no `auto_deliver`
  opt-out in v1.
- **Floor provisioning by declared dependencies (F-E2E-029 a).** `repo_checks::detect` installed
  only when `node_modules/` was ABSENT. Run `0ab5ccb8`'s nested worktree carried a `node_modules/`
  holding only vitest's cache (written when the creator ran the suite; Node had resolved the
  runner upward into the customer's clone), so the floor skipped the install, `npm run test`
  started and three path-relative suites died on ENOENT under `node_modules/wicked-crew-api-types/`
  — a deterministic denial cleared only by steering the evaluator to `npm ci`. The floor now
  installs when `node_modules/` is absent OR any DECLARED top-level dependency (`dependencies` +
  `devDependencies`; a symlinked package counts, optional/peer are not required) lacks
  `node_modules/<name>/package.json`; the `install` check's `source` names the first missing
  dependency. A failed install is reported as **dependency provisioning failed … an environment
  finding, not a verdict on the change** (with the lockfile, the reason, and the install's own
  output), never a bare ENOENT denial — the gate stays closed (deny-dominates); the reason is now
  legible. Deferred: bun / pip / pyproject provisioning (npm, pnpm, yarn handled; Cargo
  self-provisions).
- **Package-manager install fence — BEST-EFFORT (F-E2E-029 b, `src/install_fence.rs`, new).**
  During run `01234444` the creator seat put 194 MB of `node_modules` into the CUSTOMER'S CLONE
  ROOT (the worktree's parent). The claude ACP seat's record arms no OS write boundary
  (`acp.os_sandbox: false`), the bridge judged `fs/write_text_file` paths and remote-write
  commands, and nothing judged WHERE a shell command's install would land. **The exact command was
  never captured** (ACP tool calls are not logged as run events; no unit-3 transcript exists), so
  the fence closes the spellings the review could reproduce, not a proven one. On the two carriers
  that see the command text per call (the wrapped carrier's `PreToolUse` hook and the ACP
  permission bridge, beside the remote-write fence) a mutating `npm`/`pnpm`/`yarn`/`bun`
  invocation whose effective directory is OUTSIDE the unit's worktree is refused — following
  `cd`/`pushd`/`popd` (subshell `( … )` scoped), `--prefix`/`-C`/`--dir`/`--cwd`, `env -C`/`--chdir`,
  `npm_config_prefix=`, `~`, canonical spellings, and global installs (`npm i -g`, `yarn global
  add`, `pnpm add -g`, `bun add -g` — the global prefix is outside by definition). **The shell cwd is
  tracked across tool calls per `(run, unit, attempt)`** — the natural two-step `cd <clone>` then
  `npm ci` in the next call is refused on both carriers (ACP: on the per-unit fence state; hook: a
  sidecar of the attempt's decisions log, `install-fence-cwd-<phase>`), updated only by ALLOWED
  calls, reset on a new attempt. Advisory (one tool call, not the unit), answered with the remedy,
  disclosed as `workerToolCallDenied` (`reason` prefix `install fence:`). Reads (`npm ls`), scripts
  (`npm run`, `npm test`) and installs inside the worktree pass. **Known evasions it does not
  close** (independent review, 55 probes): a path carried in a shell variable (`ROOT=../..; cd
  $ROOT`, `--prefix "$ROOT"`, `$(git rev-parse …)`); a script fed by pipe, `sh -c "$(… | base64
  -d)"`, or a file (`sh /tmp/x.sh`); a symlink CREATED in the same command; program indirection
  (`npx npm`, `corepack npm`, `$(which npm)`, `node -e "execSync(…)"`, `npm exec -- npm ci`);
  shell control-flow keywords (`if cd ../..; then npm ci; fi`, `for … do`). A text scan is never
  hermetic: **F-E2E-029(b) stays OPEN until OS containment (`os_sandbox: true`) is armed for the
  seat**; until then the engine discloses the posture per seat (below).
- **`sandboxPosture` (additive event; review of #456 F4).** At distribution every agent unit's
  assigned seat discloses its write containment: `os` (the record arms the kernel write boundary,
  `acp.os_sandbox: true` — read by both carriers) or `advisory` (no OS boundary — worktree guard +
  command-text fences only, a shell can evade a text scan; the rig's claude ACP seat). Wire:
  `{session, ord, cli, posture, reason}`. The studio fold (run header beside `run-degraded`) is a
  follow-up.
- **`awaitingHuman.gateKind` (additive; review of #456 F7)** — `run_level` | `def` | `deliver` |
  `terminal` | `escalation` | `failure` | `triage`, also on the durable interaction request
  (`gate_kind`), so a consumer keys on WHY the run paused, never on the prompt's wording.
- **`worktreeRetained` (additive event; review of #456 F6)** — `{session, path, reason}` when a
  cancelled run's worktree is kept because it holds uncommitted work; the
  `WICKED_COMPLETED_WORKTREE_KEEP_DAYS` window now covers cancelled runs too (then reaped
  clean-only, as before).

### Changed
- **State-home registry: `chats` registered; `interactive` is a crew-placed root (the ONE fence
  rule change of this RC — FIX-IT-ALL L10-5, core half).** wicked-crew persists chat transcripts
  at `<state home>/chats/<id>.jsonl` (crew BC-33) and moves the interactive bridge's default docs
  root and recorder browser under `<state home>/interactive/` (crew BC-49, D-L7-1 MOVE); both
  would be refused by the intake fence as unregistered entries the moment crew creates them.
  `tests/fixtures/state-home-subtrees.json` gains the `chats` entry (`kind: dir`, `owner: crew`,
  `worker_read: none`), and the `interactive` entry drops its `env` field and names both crew
  placements in `source` — `WICKED_INTERACTIVE_ROOT` may now name any path (the crew boot-refuse
  row is crew's to delete, in the same crew release as its joins). The fence RULE SET changes once:
  one new deny (`chats`); `env` is crew's boot-preflight classification, not a deny rule. Core's
  survey is directory-driven, so the row is inert until crew's release creates the directory — the
  crew copy of the fixture re-converges byte for byte when crew lands its halves. Tests:
  `state_home_intake.rs` admits `chats/` and refuses `chats-x` (a name claim is exact, never a
  prefix); the unit list names `chats`.
- **A denied unit pauses at the escalation gate; it no longer fails the run (core#464, core#463
  item 3).** Three governed `bug` runs in one day (wicked-garden `e20a3ffb`, RC1 Phase 3 r3
  `dd5b8f54`, garden L4 `b5c2739d`) ended `unitDenied` → `sessionFailed` at their second unit:
  the read-only `reproduce` rung wrote a 146-line analysis note into the worktree, the guard
  correctly restored the tree — and the engine then ended the run, because the escalation gate
  only opened for a unit whose own def gate was `human_confirm_if: verdict_not_pass` (verify).
  The restored-tree prompt and the studio banner ("approving this gate retries the phase")
  existed and were unreachable; a governance deny on a recon command was booked two seconds after
  `unitOutputCaptured ok` the same way. Now EVERY denial the gate fold produces — the worktree
  guard, an input-governance (boundary) deny, a deterministic floor (repo checks, pinned
  validator, substance, deliverables), the output gate's policy decision, the agent judge, the
  evaluator≠creator pass — opens the `escalation` gate on the denied unit: Approve re-dispatches
  the SAME unit (attempt+1, against the tree the guard restored), Approve+steer amends it, Reject
  cancels (a dirty worktree is kept, `worktreeRetained`). `gateEscalated` gains the DENIAL CLASS on
  `condition` (`verdict_not_pass` | `evaluator_mutated_worktree` | `boundary_deny` |
  `floor_failed`) and additive fields `attempt`, `denialSource`, `defGate`, `outputCaptured`,
  `restored`, `discarded`, `suggestionRef` — what a "reassign" / "accept the captured output"
  arm (core#459, follow-up) needs without re-reading the unit. The worktree-guard prompt names
  the reverted paths. `unitDenied` still fires (observability), followed by the gate instead of
  the run end. **Behaviour change**: a `bug`/`feature`/prose-planned run whose unit is denied by
  a policy, the hook, a floor or the guard now parks `awaiting_human` (gate kind `escalation`)
  where it used to end `failed` — including under `human_confirm: none` (the prompt discloses
  the precedence, as the def-authored escalation already did) and on the CLI / bus-bridge /
  campaign lanes, whose runs need a `confirm_gate` to proceed. The legacy SYNC lane
  (`Core::launch` → `run_session`) is untouched. Worker FAILURES (a CLI that exits non-zero,
  triage `fail`, elicitation loss) still fail the run — that lane is core#461's. Consumers keying
  on `condition`: a repo-checks / pinned-validator denial on the def-gated `verify` phase used to
  escalate as `verdict_not_pass` and now reports `floor_failed` (`defGate: true` still marks the
  def-authored pause); crew's `GateEscalatedEvent` type gains the additive fields (follow-up).
- **Evaluator notes root (core#464 item 2).** A bound read-only agent unit (an evaluator or
  recon rung of a run with a worktree) is given a per-unit NOTES ROOT —
  `<temp>/wicked-core-notes/<run>/unit-<ord>`, engine-owned, OUTSIDE every worktree and the
  customer's clone — on `WorkUnit.notes_root` (additive, `notesRoot` on the run DTO when set),
  joined into that unit's write boundary (`extra_write_roots` of its governance context, so every
  carrier arms it), and named in the guard-only seat's read-only instruction ("write them ONLY
  under …"). The guard compares the worktree and nothing else, so a note there never trips it; a
  creator keeps its declared write roots; a claude/codex seat with a read-only lever is refused
  write-class calls at its boundary as before and is not told about it.
- **Cancel keeps a dirty worktree (F-E2E-028).** `cancel_run` FORCE-discarded the worktree; run
  `01234444`'s creator fix (3 files) survived only as an unreferenced tree object after the
  operator rejected an escalation gate, while the evaluator's discarded edit was kept under
  `refs/wicked/suggestions`. Cancel now reaps by the rule every other terminal status uses
  (FINDING-003, `reap_worktree_if_clean`): a clean tree goes, one holding uncommitted work stays and
  is named on stderr. A reject at the new deliver gate is the same cancel over verified, unpushed
  work — its prompt says the worktree is kept.

- **Wave 6 — the governed testing journey (acceptance findings F-7R2-005/006/012/013/019).**
  - **Worker remote-write fence (F-7R2-012).** A worker seat opened wicked-studio PR #258 from
    its own shell (`git push`, `gh pr create`) on the daemon's ambient `gh` login; the ledger
    recorded `delivery: "none"`. Delivery is the deliver phase's job. Three layers, one module
    (`src/remote_write_fence.rs`): (1) claude Bash deny rules spelled as the CLI enforces them
    (`Bash(git push:*)`, `Bash(gh pr create:*)`, `Bash(gh api:*)`, `Bash(gh release:*)`, …) joined
    into every Bash deny list — the shared worker `settings.json`, each per-session file and ACP
    `session/new` options, the council ballot; (2) a segment-wise command filter on both carriers
    that see the command text — the wrapped carrier's `PreToolUse` gate hook and the ACP
    permission bridge — refusing `cd x && git -C x push`, `sh -c 'gh pr create …'`, `gh api -X
    POST …` while letting `gh pr view`, `gh api` GETs and local git through; a refusal is ADVISORY
    (one tool call, not the unit), answered with the remedy and disclosed as
    **`workerToolCallDenied` {session, ord, attempt, cli, carrier, role, tool, command, reason,
    remedy}** plus a log line — DENY-DOMINATES on git (independent review of #449, FN-1/FN-2): a
    `git` verb not in the builtin allow-list is refused as a possible alias, `-c`/`--config-env`/
    `GIT_CONFIG_*`/`git config` overrides of `alias.*`, `url.*`, `remote.*`, `credential.*`,
    `core.sshCommand`… are refused before the verb is read, `gh alias` is refused whole, and the
    parser reads `bash -e -c`, `gh pr -R o/r create`, `gh api -XPOST`, unquoted `cmd /c`,
    `timeout -k`, array-valued ACP commands (codex `shell`) and prose titles — and, after the r2
    review's live-git corpus, `bash -euo pipefail -c`, `bash -c -e`, `busybox sh -c`, a DECODED
    PowerShell `-EncodedCommand` (UTF-16LE base64; an undecodable payload is refused), `env -i`,
    `script -c`, `git subtree push`, `init.templateDir`, `gh ssh-key|gpg-key add`, `gh codespace
    create`, `gh extension install`, and every plaintext credential read (`git credential`,
    `git credential-store|cache|osxkeychain|…`, `gh auth token`, `gh auth status --show-token`);
    (3) every seat spawn (wrapped, ACP, ballot — the inherit hatch included) strips the
    `GH_*`/`GITHUB_*` tokens AND `SSH_AUTH_SOCK`/`GIT_SSH*`/`GIT_ASKPASS`/`GIT_CONFIG_*`/
    `GIT_EXEC_PATH`/`GIT_ALLOW_PROTOCOL`, aims `GH_CONFIG_DIR` at an engine-owned credential-less
    directory, sets `GIT_CONFIG_NOSYSTEM=1`, re-points `GIT_CONFIG_GLOBAL`/`GIT_CONFIG_SYSTEM` at
    seat-owned files that COPY the operator's identity and presentation keys (`user.*`,
    `core.editor`, `diff.*`, `color.*`, `filter.*`, … — never `[include]` their file, never
    `url.*`/`remote.*`/`credential.*`/`alias.*`/`include*`/`core.sshCommand`/`http.*`/
    `protocol.*`/`init.templateDir`; the r2 review reproduced an operator `url."git@github.com:".
    pushInsteadOf` riding in through the include and sending a fenced https push to ssh) and
    RESET credential helpers and askpass, replaces git's ssh with a program that does not exist
    (`GIT_SSH_COMMAND` and `core.sshCommand` = `wicked-nopush-ssh`), refuses the ssh, git and
    ext transports outright (`protocol.<name>.allow = never` — the only way to reach the
    scp-like `user@host:` and bare `host:` remotes no URL prefix enumerates), and carries a push
    kill on every URL-form transport with `-c` precedence (`url.wicked-nopush://.pushInsteadOf`
    for https/http/`ssh://`/git/`git@`/`file://`/absolute and Windows paths). Exactly what layer
    3 guarantees: a `git` running with the seat's environment intact cannot push anywhere —
    https, `ssh://`, `git@host:`, `user@host:`, `host:`, `git://`, `file://`, a path — whether
    the remote is spelled on its command line, in the repository's config or through an operator
    `pushInsteadOf`, and cannot read a credential helper; fetch over https, `file://` and local
    paths keeps working, fetch over ssh/`git://` no longer does (the engine performs the base
    fetch; a seat cannot fetch a PRIVATE https remote either — helpers reset, no gh login). Not
    covered by layer 3, stated: a `git` carrying its own `-c` override of a fenced key (`-c
    protocol.ssh.allow=always -c core.sshCommand=ssh` — command-line `-c` outranks the
    environment entries) or its own `GIT_SSH_COMMAND`, and a seat that scrubs its environment
    (`env -i`) first — each refused as a literal by layer 2, each the stated script-file limit
    otherwise. Fixture-tested (`wicked_apps_core::spawn::fence_remote_credentials`) against
    `ssh://`, `ssh://user@`, `git@host:`, `nobody@host:`, `host:`, an https remote the operator's
    global config rewrites to ssh, `file://` and path remotes, with a stub `ssh` on `PATH`
    proving ssh is never reached under the fence and IS reached by the unfenced controls, while
    the deliver tool phase (`run_tool_cmd`, no seat config) keeps the daemon's login and still
    pushes. Carrier coverage, stated: the per-call command filter runs on the wrapped CLAUDE gate
    hook and the ACP bridge; wrapped non-claude single-shot seats and ACP chat sessions are fenced
    by layers 1 (claude only) and 3. The Bash rules ride the council ballot's own argv too (not
    only the shared worker file), and `~/.config/gh`, `~/.config/git`, `~/.git-credentials` join
    the read fence.
  - **Health-aware routing with `degradedReason` (F-7R2-006).** `AgenticCli.health: Option<{usable,
    reason}>` (additive, serde-default) carries the launcher's sign-in/usability verdict; a seat
    with `usable: false`, or one that fails authentication IN the run (a `not_logged_in` council
    ballot, a worker exit with an auth refusal, an ACP `auth_failed`/`unauthenticated`
    handshake), is BENCHED for the run — persisted as `AgentSession.benched_seats [{cli, reason,
    source}]` — and never convened (`councilConvened.clis` names only eligible seats), never the
    evaluator≠creator reassignment's pick, never a failover target, never a triage or agent
    judge. `unitDistributed.degradedReason` is now set on EVERY routing arm whenever eligible <
    configured ("N of M seats benched: codex (signed out — launcher), pi (not_logged_in —
    ballot)") — the Council arm used to emit `null` unconditionally. An all-benched roster
    refuses the plan by name instead of parking the run at a human gate per unit. The default
    and triage judges draw from the registry seats the RUN configured (`session.clis`) minus the
    bench — never a registry seat the launcher did not seat — and a judge seat that refuses with
    an authentication failure is benched (`source: "judge"`) so the next unit never re-tries it
    (review RT-1). core#447's registry `credential`/free-tier declaration is NOT folded here (see
    the PR body): `health` is the carrier either way and can be filled from the declaration when
    it lands, with no wire change.
  - **Default repo-checks floor + judge, or an honest UNGATED (F-7R2-005).** Every PROSE-planned
    agent unit — and every agent unit of a def that declares no `verified_evidence` phase —
    carries `WorkUnit.default_floor` (plan-time; a def that verifies owns its floor, so the
    `bug`/`feature` `fix` gate is not hard-failed on checks the def routes to `verify`'s human
    gate). Such a unit takes a worktree baseline at dispatch; when it CHANGED its tree it gets the
    DEFAULT floor — the repository's own checks (`repoChecksEvaluated`, the deliver-lift machinery
    incl. `verified_tree`) — and an agent judge distinct from the creator against an
    engine-authored criterion when an eligible non-creator seat exists. **`gateEvaluated.ungated: bool` +
    `ungatedReason: string | null`** (additive): `true` when no machine layer gated the unit (no
    floor, no judge, empty policy selection — the vacuous default-allow run b86c14c1 passed seven
    times), with the cause per absent layer ("no judge: no eligible judge seat distinct from
    creator 'claude' …"). On a host with no OS sandbox the DEFAULT floor discloses instead of
    denying (the declared `verified_evidence` floor stays fail-closed) — and the cause is ON THE
    WIRE whether or not a judge ran (review FL-1/FL-2): **`repoChecksEvaluated.sandboxLevel`,
    `sandboxError`, `detectError`** and **`gateEvaluated.floorNote`** (why the deterministic
    layer is absent, whenever it is) + **`judgeSkippedReason`** (why no judge was convened for a
    unit that wanted one). A changed tree with no check report denies fail-closed. The marker is
    "no `verified_evidence` phase AFTER this unit" (FL-3). Cost, stated (FL-4): the repository's
    own checks run once per tree-changing prose unit (bounded by `CHECK_TIMEOUT`/`INSTALL_TIMEOUT`
    per check); a repo with no detectable manifest yields `passed: true, checks: []` — consumers
    render "0 checks detected", never "checks passed".
  - **Auth fallback kinds, no wrapped retry (F-7R2-019).** `acpFallback.fallbackKind` gains
    `auth_failed` (the handshake's `authenticate` failed) and `unauthenticated` (`session/new`
    refused after `authenticate`, or no method advertised) — pi's 401 used to be filed as
    `binary_unavailable`. No auth kind (`auth_required` included) is followed by the single-shot
    wrapped fallback: it runs under the same worker home and fails identically; the unit fails
    with the seat's own words and the actor benches the seat.
  - **Run branch recorded; worktree retained (F-7R2-013).** `AgentSession.run_branch`,
    `base_commit` and `finished_at` (additive) are durable; `runBaseResolved` gains `runBranch`.
    A COMPLETED run's worktree is kept until the run is archived (`ArchiveRun` reaps clean-only)
    or `WICKED_COMPLETED_WORKTREE_KEEP_DAYS` (default 14; `0` = reap at completion) elapses — the
    boot reaper honours the window AND every run completion sweeps expired retained trees (review
    RN-1: no longer boot-only); a retained tree has its IGNORED files (`node_modules`, `target/`)
    dropped at completion (`git clean -fdX`), never its tracked or untracked-not-ignored files.
    Failed/cancelled runs are unchanged.

### Fixed
- **Seat-bench gap: a dead-class ballot followed by the dispatcher's own abstention benched
  nothing (core#461; F-SMOKE-002, F-RC2-023/029).** The council reported ONE outcome per seat per
  council — the latest ballot — so a seat that failed round 1 on `quota_exhausted` /
  `not_logged_in` / `not_installed` and was then health-gated for the runoff reached the run-level
  ledger as a `Benched` abstention alone, which `seat_ballots` dropped: the ledger saw no
  evidence, the seat stayed routable, `degradedReason` did not name it, and `evaluator_distinct`
  seated it (run 390b273e: copilot after 5/5 quota ballots; the worker died in 16 s). The council
  now keeps EVERY ballot's seat failures (`PollStatus.seat_failure_history` / the task record's
  `seat_failure_history`, additive; `seat_failures` is still the latest round) and the ledger
  tallies every round, one ballot per seat per round. The dispatcher's `Benched` abstention is
  recorded and read as CORROBORATION of a dead-class ballot beside it (`quota_exhausted (1/2
  ballots)`; `not_logged_in` / `not_installed` still bench on first occurrence), as part of the
  dispatcher's own streak after a timeout (`timed_out` once timeouts + abstentions reach the bench
  threshold, with at least one timeout), and as proof of nothing on its own. One vote still keeps
  a seat; an unclassified failure still proves nothing.
- **A worker that exits on a dead-seat refusal no longer dies through the triage judge
  (core#461 b).** With an operator in the loop, every non-environment worker failure on attempt 0
  went to the LLM triage judge FIRST — a classified seat refusal (`quota_exhausted`,
  `not_logged_in`, `not_installed`) included — and the judge's `fail` was run-fatal with no gate;
  the failover ladder below it (bench + next eligible seat, crew#277) was never reached. A
  classified seat refusal now skips the judge and takes the ladder: the seat is benched (as
  before), the work moves to the next eligible seat and the run continues. When NO eligible seat
  remains and a human is present, the run PAUSES at core#464's escalation gate
  (`gateEscalated.condition: "dead_seat"`, `awaitingHuman.gateKind: "escalation"`, prompt naming
  the seat, the class and the reassign lever) instead of `sessionFailed`;
  the unit carries a structured `dead_seat` denial for the gate's reassign arm to key on.
  Autonomous runs (`human_confirm: none`) keep the standard fail contract.
- **`unitDistributed.distinctnessFallback` (core#461 c).** The evaluator≠creator fallback — a
  review/test unit that STAYS on a seat that built what it checks because no eligible seat
  distinct from the builders admits it — was disclosed in `degradedReason` prose only, and only
  when a bench emptied the pool (a single-seat roster said nothing). It is now a first-class field
  on the event, the `Distribution` and core-ts' `UnitDistributedEventJson`: `"creator_seat"` when
  the fallback applies, `null` otherwise, emitted unconditionally (the `seatConstraint` rule);
  `degradedReason` reads exactly as before. The fallback seat is always a still-eligible one.
- **A roster with no eligible seat is refused at launch (core#461 d; F-RC2-041).** A launch whose
  every configured seat the launcher declared unusable (`health.usable: false`) was ACCEPTED and
  died 2 s later at distribution with an `error` event and no gate — after the composer had said
  "Ready to send" (run e5999520: "5 of 5 seats benched"). `launch_run` now refuses it synchronously
  when the plan needs a seat — the TYPED `NoEligibleSeat` error (the `RunBusy` / `RunExists` rule;
  `no eligible seat for <run>: N of N seats benched: <seat> (<cause> — launcher), …`) — with no
  session persisted; an empty roster is untouched (a tool-only plan needs no seat, F-E2E-011; a
  plan that does keeps its distribution-time refusal).
- **Routing benches a seat that is dead for the run, not only one that is signed out (F-7R3-001).**
  Run c7e42297 seated the review unit on copilot through `evaluator_distinct` after copilot had
  failed EVERY council ballot with "exceeded your monthly quota" — the wave-6 bench (#449) fired
  on `not_logged_in` and the launcher's `health.usable: false` only, so a quota-exhausted seat
  stayed routable and the run headed for a failure-escalation gate. The council now classifies
  two more causes on `councilSeatFailed.reason` — **`quota_exhausted`**, judged as a REFUSAL
  FRAME (the seats' own messages: a self-framed provider sentence or API code anywhere in the
  judged output — `exceeded your monthly quota`, `hit your usage limit`, `usage limit reached`,
  `too many requests`, `insufficient credits`, `credit balance is too low`, `billing details`,
  `payment required`, `rate_limit_error`, `insufficient_quota`, or a generic quota word — `quota`,
  `rate limit`, `usage limit`, as whole words — beside refusal phrasing — `exceeded`, `exhausted`,
  `reached`, `hit your`, `insufficient`, `out of`, … — on one of the last six lines and only under a non-zero exit; never `rate_limiter`, `RateLimiter`, `rate
  limiting`, `the usage limits section` or `the rate limit middleware has no tests` on their own,
  and never a bare `429`/`402`) and **`not_installed`** (a `Command::spawn` `NotFound`, judged
  from the error kind, never from text) — and the distribution keeps a per-seat ledger over every
  council it convened. A seat
  is benched for the run when a ballot fails authentication or cannot spawn (on first
  occurrence, as the auth rule always did), or when it returned NO vote on any ballot and every
  failure was quota-class, or it timed out on at least the dispatcher's own consecutive-failure
  streak (`WICKED_COUNCIL_SEAT_BENCH_THRESHOLD`, default 2) with no vote in between.
  Deny-dominates, in both directions: one successful ballot keeps the seat (a mixed record is
  not a dead seat) and an unclassified failure is not proof of one. Same bench, same
  `benched_seats` persistence, same `degradedReason` on every later `unitDistributed` — now
  naming the kind and the count: `1 of 5 seats benched: copilot (quota_exhausted (3/3 ballots)
  — ballot)`; a unit the council had handed to such a seat is reassigned with the cause
  ("council picked 'copilot', which exhausted its quota on its ballot (…); reassigned to
  'codex'"). The worker and judge paths classify with the same frame (`classify_refusal`:
  authentication over the whole transcript, the quota frame over its last 2 KiB) and bench by the
  same deny-dominates rule — `quota_exhausted` only while the seat has NO successful unit in the
  run (reason `quota_exhausted (no success in the run)`; one refusal beside a success is a flaky
  provider, not a dead seat), `not_logged_in` / `not_installed` on first occurrence; the wrapped
  runner's `(could not run …)` line is `not_installed`. **`UnitEvidence.judge_refusals`**
  (additive, `#[serde(default)]`) carries the judge's refusals with their cause beside the
  unchanged `judge_auth_refusals`. When the bench leaves no seat distinct from the builders, a
  review/test unit stays on its creator seat and `degradedReason` says so ("evaluator≠creator not
  enforceable for unit N: it stays on creator seat 'x' …") — never a routing error, never a silent
  stall; the gate still reports UNGATED unless the repo-checks floor gates it. A bench-free roster
  is unchanged on stderr and on the wire (a single seat stays silent, as before). Wire: additive
  (new `reason` tokens, new free text on `degradedReason`, one defaulted field); crew 0.7.31 keeps
  working. `BenchedSeat.reason` is free text and heterogeneous by design — the bare `not_logged_in`
  token, `quota_exhausted (k/n ballots)`, `not_installed (k/n ballots)`, `timed_out (k/n ballots,
  no vote returned)`, `quota_exhausted (no success in the run)`, or the launcher's own words —
  consumers render it, never parse it (api-types already declares `reason: string`; its doc line
  naming only `not_logged_in`/`unauthenticated` is crew's to refresh in 0.7.32).
- **core-ts build-from-source fixed; CI now syntax-checks the finalizer.** #444 left four unescaped
  backticks (`role`, `posture`, `role`) inside the template literal that `scripts/finalize-dts.mjs`
  emits the `CoreEventJson` doc block from, so the script no longer parsed (`SyntaxError: Unexpected
  identifier 'role'`) and `npm run build` / `build:debug` in `crates/wicked-core-ts` failed from
  source — wicked-crew's CI step "Build wicked-core-ts from source" went red on every PR. The
  published `wicked-core-ts@0.7.21` is unaffected: the release path ships the COMMITTED `index.d.ts`
  and never runs the finalizer. Nothing here caught it because nothing EXECUTED the script — the
  crate's lockstep test compares it as text (`include_str!`, unescaping \` first, so an escaped
  and an unescaped backtick read the same) and the tsc step `npm ci --ignore-scripts`. The core-ts
  CI job now `node --check`s the script AND runs it against the committed `index.d.ts`, requiring a
  byte-identical result. No shipped artifact changes; no version bump.
- **A plan whose every unit is a Tool executor needs no CLI seat (F-E2E-011).** On crew 0.7.31 +
  core-ts 0.7.22 every `onboarding` run failed about one second after launch: crew hands the
  tool-only workflow an empty seat pool by design (wicked-crew#533 — its two `wicked-estate`
  phases convene no council), and the wave-6 routing core (#449) refused the plan for an empty
  eligible seat set BEFORE it looked at executor types — `sessionStarted {cliCount: 0}` → "no
  eligible seat … every configured seat is benched — (sign a seat in, or add one …)" →
  `sessionFailed`, a remedy for a run that seats nobody. No registered repo got a graph. The seat
  requirement is now per UNIT: a plan whose every unit carries a `tool_cmd` is routed `tool`
  before any eligibility verdict (the bench still rides each distribution and is persisted as
  before), and the refusal fires only when at least one planned unit needs a seat — a tool unit
  beside an agent unit on an empty or all-benched roster is refused exactly as before, by the same
  message. Proven through the engine, not the routing function alone: the SEEDED `onboarding` def
  launched with `clis: []` against a registered repo distributes both units to `wicked-estate`,
  spawns them with the repo bound in, and completes; a tool + agent plan with `clis: []` still
  fails with the existing message; the #449 bench tests are unchanged. Wire: additive
  (`unitDistributed` reads exactly as before). No version bump.
- **Creators keep `Write`/`Edit` inside their granted write roots; the read-only fence is for
  evaluators (acceptance finding F-4R2-004, wave 5).** F-036's read-only posture was keyed on the
  worktree guard's marker alone (`worktree_guarded` = `!executes_code && !tool`), which is a
  SUPERSET of "evaluator": a CREATOR whose deliverable is a document outside the tree also declares
  `executes_code: false` — every wicked-crew interactive seam (`interactive-draft/edit/chat`:
  `draft`, `edit`, `revise`), steering `propose`, repo-learn `capture`, `memories` `store`. Those
  runs are UNBOUND and launch with `extra_write_roots` = the per-run inbox the deliverable must
  land in; the launch validated the root, the deliverable floor looked for the file there — and
  the ACP permission boundary refused the creator's `Write` of that very file before the gate (which
  carried the root in `boundary.roots.write`) could see it, logging "DENY (read-only evaluator,
  unit 2)" for a creator. `draft`/`edit` workers routed around it via `Bash`; both
  `interactive-chat` `revise` workers respected it → prose instead of `revised.html` → deliverable
  floor failed → `sessionFailed` (runs 37f020cc 10:39:39Z and 2c56cea1 10:48:29Z). The write
  posture is now derived per unit from its ROLE, the guard marker and whether the run has a tree
  (`write_posture::WritePosture::of`), one derivation read by every carrier: `executes_code: false`
  + evaluator/neutral ⇒ **read-only** (unchanged: every write-class call refused, bash stays);
  `executes_code: false` + creator + BOUND ⇒ **deliverable-roots** (writes allowed inside the
  launch-validated `extra_write_roots`, refused into the tree under review and anywhere else — the
  worktree guard still holds the tree); `executes_code: false` + creator + UNBOUND ⇒ no fence (the
  ordinary cwd + extras boundary; there is no tree to protect). `executes_code: false` keeps meaning
  "does not change the tree under review", never "writes nothing". Applied on the ACP permission
  bridge (`AcpWritePosture`, judged before any gate for admitted and unadmitted seats alike), the
  gate hook's phase scope (`WICKED_NO_CODE_SCOPE` keeps the `1` spelling for read-only — so a
  same-version pre-posture hook binary on PATH still reads an evaluator's fence as ON — and adds
  `deliverable-roots`; the creator's roots ride `WICKED_DELIVERABLE_ROOTS`, exactly the extras, so
  the hook and the ACP fence judge one identical root set — never the repo-graph key dir the
  filesystem boundary also admits), the wrapped argv lever and the PTY session
  (only the read-only posture takes `--sandbox read-only` / `--exclude-tools`; a deliverable-roots
  creator on a lever-less seat is guard-only and told so in its prompt), and process/session
  isolation + quiesce (any fenced unit). The read-only-requires-wrapped reroute applies to the
  read-only posture only — a creator is never sent to a carrier whose lever would refuse its
  deliverable. Wording: the log line names the posture and the role (`DENY (deliverable-roots
  posture, creator unit 2)`), the reason says `plays creator`/`plays evaluator`, and
  `evaluatorToolCallDenied` gains `role` (`creator` | `evaluator` | `neutral`) and `posture`
  (`read-only` | `deliverable-roots`) — the type name is historical; consumers read `role`. Tests:
  the posture table, the gate hook's creator fence (in-tree refused, declared root allowed, `..`
  judged on the resolved target, wording never says evaluator), the ACP fence (creator allowed
  inside its root / refused in-tree, outside, and path-less; evaluator refused everywhere), the
  reroute exemption, and a regression fixture replayed from run 2c56cea1's persisted unit, session
  and `session/request_permission` frame (`tests/fixtures/f_4r2_004_chat2_revise_write.json`).
  Crew's workflow declarations were already right (`role: creator`, `executes_code: false`,
  deliverable in `extraWriteRoots`) and are unchanged.
- **Chat scope validator hardening (core#410 follow-up; reviewer R11/b1–b3).** A `.`/`..` segment
  anywhere in a chat scope's cwd, read roots or graph is refused by spelling before any containment
  check (the worker-home rule, `spawn::refuse_dot_segments`), and a path whose MISSING tail still
  carries `..` is refused rather than re-appended lexically — `/tmp/missing/../../<state home>`
  could read as under the temp base while the kernel resolved it into the state home; launch extra
  read/write roots now refuse any `.`/`..` segment in their spelling (was: only an unresolvable
  tail). Every read root must be an existing DIRECTORY (a hard link to `core.db` placed elsewhere, a
  plain file or a missing path is refused). Scoped-chat admission now also rests on the PROCESS the
  spawn produced: a seat relying on the kernel write floor is refused when the floor did not arm
  (`sandbox_downgrade`), a governance-reliant seat when the version pin did not prove the admitted
  adapter (`governance_verified == false`) — reported as `ChatSessionFailed` with the reason.
- **Per-seat configuration roots for EVERY CLI; a seat's startup banner never reaches the answer
  (acceptance findings F-010 / F-068, core#410).** FINDING-061 / F-030 isolated the CLAUDE seat
  (`CLAUDE_CONFIG_DIR` → the engine-owned worker home); every other seat kept running on the
  OPERATOR's own configuration — `~/.codex`, `~/.pi/agent`, `~/.copilot`, `~/.config/opencode` +
  `~/.local/share/opencode` — so a chat seat loaded the operator's personal skills and extensions
  (a retired skill set) and pi streamed its 4.8 KB startup banner listing them as the answer's
  opening, and a fresh `WICKED_WORKER_HOME` reported claude signed-out but the others signed-in off
  the operator's logins. One resolver now decides every seat spawn — ACP worker AND chat, council
  ballot, wrapped worker (`wicked_apps_core::spawn::seat_config_for` / `SeatCli`): claude keeps
  `<worker home>/claude`; codex gets `CODEX_HOME=<worker home>/codex`; pi
  `PI_CODING_AGENT_DIR=<worker home>/pi`; copilot `COPILOT_HOME=<worker home>/copilot`; opencode
  `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` under `<worker home>/opencode/{config,data,
  state}` (its own `OPENCODE_CONFIG_DIR` only ADDS a directory — the global one is still read — so
  the XDG bases move; documented side effect: git/gh inside an opencode seat resolve their XDG
  config there too). Every FOREIGN seat variable (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
  `PI_CODING_AGENT_DIR`, `COPILOT_HOME`, `OPENCODE_CONFIG_DIR`) is STRIPPED; roots are created
  private (0700) and no-follow checked; the `WICKED_WORKER_INHERIT_OPERATOR_CONFIG` hatch inherits
  everything, as before. opencode's extra config file (`OPENCODE_CONFIG`), inline document
  (`OPENCODE_CONFIG_CONTENT`) and inline credentials (`OPENCODE_AUTH_CONTENT`) are stripped too
  (the skills composition still bases itself on the daemon's ambient document for governed opencode
  units with delivery — unchanged here); agy, which has no config-home variable, runs quiet
  (`AGY_CLI_HIDE_LOGO=1`, `AGY_CLI_HIDE_ACCOUNT_INFO=1`). **Behaviour change:** codex / pi /
  copilot / opencode seats now start signed OUT until the operator signs in the seat root once —
  every seat's `login_invocation` names
  it (`CODEX_HOME="<root>" codex login --device-auth`, …), so the studio's Sign-in terminal signs in
  the directory the seats read; copilot's OAuth token stays in the per-user keychain (config
  isolated, keychain not). agy has no known configuration-home variable and is isolated by stripping
  alone. A stream-aware `BannerGate` on chat turns holds only a pi-banner-shaped head and releases
  everything else at once, so the banner never enters `ChatDelta` (the assembled reply was already
  stripped at its seam).
- **Chats run in a recorded SCOPE, never the daemon's cwd (F-067, core#410 / crew#502).**
  `chat_open` used to fall back to `std::env::current_dir()` — the DAEMON's working directory — and
  advertised no estate MCP ("repo-less exploration"). It now takes a `ChatScope { cwd,
  code_graph_db, read_roots }` recorded per chat: the seats run in the scope's cwd (omitted ⇒ a
  private `<tmp>/wicked-core-chat-<id>` of the chat's own), their `session/new` advertises the
  READ-ONLY estate MCP over the scope's graph (DES-GROUNDING-001 — the grounding governed workers
  get) and the scoped repository roots as a claude seat's `additionalDirectories`; a seat re-warmed
  after an eviction lands in the same scope; `chat_list` reports it. **Behaviour change:** a
  SCOPED chat admits only seats that can be held to its read-only roots — an adapter admitted to
  input governance (claude, opencode) or a seat whose `[cli.acp]` record arms `os_sandbox`;
  pi / codex / copilot / agy (as registered: no permission requests, no floor) are refused for
  scoped chats by name with the remedy, and admitted to unscoped chats. The read roots are read-only
  IN FACT, for every seat: a claude seat's session fence denies `Edit`/`Write`/`NotebookEdit` under
  them, and every seat's `session/request_permission` is judged against the chat's boundary (the
  scratch root writable, the roots readable, nothing path-bearing beyond either) — a chat turn used
  to answer every permission request `allow`. The scope is validated before it is recorded:
  absolute roots outside the engine's own trees (`validate_extra_read_roots`), an existing graph
  that is never a top-level file of the engine's own state home. core-ts: `chatOpen(chatId,
  clisJson, cwd?, scopeJson?)` (`{"codeGraphDb"?, "readRoots"?}`), `chatSend`'s `cwd` accepted and
  ignored, `chatList` rows gain `cwd` / `codeGraphDb` / `readRoots`.

### Added
- **codex skills lever — the engine-minted `CODEX_HOME/skills` is populated from the pinned
  snapshot (acceptance finding F-079, core#441; closes the core#400 residual).** codex has no
  per-launch flag for skills, so until core#426 minted a per-seat `CODEX_HOME` it had no
  wicked-owned lever (`Absent`): a skill-bearing codex unit was refused `NoLever` by name and a
  skill-less one told its method was "NOT loaded". `SkillsLever::CodexSkillsDir` now populates
  `<CODEX_HOME>/skills/<frontmatter name>/` — the deliverable portable skills FLAT by name (the
  shape crew's `views/copilot` takes), COPIES (codex forbids symlinks; the read-only bit is cleared
  so a later generation can remove them on Windows too), a skill's OWN files with any indexed
  skill nested below it excluded (it lands under its own name), and a `.wicked-skills-gen` marker
  keyed by generation + content hash so an unchanged generation is a no-op and a new one replaces
  exactly the entries the previous one wrote; nothing else under `CODEX_HOME` — never the
  operator's own `~/.codex` — is touched (an entry no marker lists is carried across unchanged; one
  that collides with a skill's name refuses by path). Populations of one seat home are SERIALIZED
  by an exclusive OS file lock (`<CODEX_HOME>/.wicked-skills.lock`) — every unit of every run on a
  daemon shares the one `<worker>/codex`, and units run on parallel threads — and every generation
  is built COMPLETE in a uniquely named sibling directory and swapped into place by rename, so a
  seat never spawns against a half-built tree, a waiter re-checks the marker under the lock, and
  crash debris is swept on the next population. Both carriers populate BEFORE the seat spawns and
  before `skillsSnapshotHanded {path: "wrapped_cli" | "acp", cli: codex}` is emitted, through the
  one seat-config resolver; a failure refuses the launch (`SkillsError::SeatHome`), never a launch
  without the skills its directive names. The lever is carrier-independent (codex behind
  `codex-acp` is judged as codex, like pi behind `pi-acp`). Under the inherit-operator-config
  hatch there is no minted home, so codex is handed NOTHING: a skill-bearing codex unit is refused
  `NoLever` naming the hatch, a skill-less one runs exactly as before (no population, no
  handoff). Admission's portability and parent-nesting rules apply to codex exactly as to pi;
  `NONPORTABLE_SEAT` and the views are unchanged.
- **Seats are handed the garden launcher root, and the ACP skills lever is judged from the SEAT
  binary (acceptance finding F-079, core#441).** Every seat that receives a skills delivery — pi,
  copilot, opencode, claude, on both carriers — now also gets `WICKED_GARDEN_ROOT=<pinned snapshot
  root>` and `<root>/scripts` at the front of `PATH`, both derived from the SAME generation the
  skills came from (`SkillsDelivery` carries its root), so wicked-garden's `wicked-garden` launcher
  resolves the snapshot's synced `.venv` and never an npm package of another version; a seat handed
  nothing (codex, agy) gets neither. Over ACP the lever is decided off the SEAT binary for the
  levers that ride the environment: pi behind the separate `pi-acp` bridge is judged as pi (was
  `Absent` — handed nothing, told its skill was "NOT loaded in this session", and the rig's pi unit
  emitted no `skillsSnapshotHanded`), and the bridge is handed the deliverable portable skill
  directories as `WICKED_PI_SKILL_DIRS` (one OS path-list — `:` / `;` — in `--skill` order; the
  crew-side bridge, wicked-crew#531, turns it into `--no-skills --skill …`; the variable being
  SET is the delivery — an EMPTY value is a delivery of zero portable skills and means
  `--no-skills` alone, exactly what the wrapped carrier spells, so discovery is off on both
  carriers; UNSET means no delivery), with
  `skillsSnapshotHanded {path: "acp", cli: <seat key>}` emitted once per spawn; a skill-bearing pi
  unit over ACP is no longer refused `NoLever`. An argv-only lever (copilot's `--add-dir`) still
  needs the carrier to BE the CLI. A skill directory that cannot be spelled in the path-list
  refuses the launch naming the variable (never a truncated delivery). Admission,
  `NONPORTABLE_SEAT`, `deliverable_portable` and the views are unchanged; codex stays lever-less
  (follow-up on the same issue).
- **Dead letters carry when and who; the emit seam gets a read side and a drain (wicked-crew#495,
  acceptance finding F-022).** Every record the emit seam spools to the dead-letter outbox
  (`wicked-apps-core::emit`, `WICKED_APPS_EMIT_DEADLETTER`) is now stamped with `ts` (epoch
  milliseconds, the CoreEvent convention), `pid`, and `origin` — the launcher's "who am I" from the
  new `WICKED_APPS_EMIT_ORIGIN` variable (`emit::ORIGIN_ENV`; wicked-crew `serve` exports
  `wicked-crew@<version> serve pid=… port=… db=…`), absent when unset. Before this a host-wide
  outbox of 3,400+ governance events (every default install dead-lettered every conformance claim,
  phase transition and rule-lifecycle event, because nothing set `WICKED_ESTATE_DB`) had no
  recoverable order and no way to tell two daemons' entries apart. Two library functions and two
  `Core` statics on `wicked-core-ts` close the loop: `emit::count_events(&store)` /
  `Core.eventStoreCount(dbPath)` (EVENT nodes on a store, read-only — crew's `/diagnostics`
  reports `governance.records.total` / `sinceBoot`), and `emit::replay_outbox(path, &mut store)` /
  `Core.replayEmitOutbox(outboxPath, dbPath)` (each record lands as the EVENT node it should have
  been, with its ORIGINAL `ts` restored so id order stays chronological, plus `replayed: true`,
  `replayed_at_ms`, `deadletter_reason` and `spooled_by` provenance; torn or non-record lines are
  reported verbatim in `{ read, replayed, already_present, failed: [{ line, reason }] }`, never
  re-spooled and never fatal — behind `wicked-crew governance replay`). Replay is IDEMPOTENT: a
  replayed node's id is the spool line's SHA-256 (first 16 hex) plus its original stamp — never the
  replaying pid or a fresh sequence — so the same line replayed twice (a second run on an archive,
  a restore-and-retry) lands once and is reported `already_present`; each record is its own
  autocommit upsert, so a failed record leaves no open batch for the next one to commit into and is
  repaired by the next replay. Byte-identical UNSTAMPED lines (pre-stamp dead letters) are
  content-addressed with no stamp to tell them apart, so they conflate onto one node (the second
  is `already_present`); stamped lines never conflate unless `ts` and content both match. The
  `open shared store failed: …` reason redacts URL userinfo before it reaches stderr or the spool —
  greedily, up to the URL's last `@`, so a raw password containing `/`, `?` or `#` is still
  redacted — and `replay_outbox` redacts a legacy record's `deadletter_reason` / `spooled_by`
  before they become store metadata (#428). No default changes: the spool path resolution and the
  store resolution are untouched; crew resolves and exports both variables from its state home.
- **Evaluator phases cannot mutate the worktree; `verify` runs the repo's own checks as a
  deterministic floor (F-036 / F-039).** The acceptance run's `bug/verify` evaluator (codex,
  unchecked — governance is claude-only) REWROTE the fix it was reviewing and passed its own gate
  on the one criterion "the run left a change in its worktree", after a `fix` gate that had
  evaluated nothing (`agentVerdict: None, hasDeterministicFloor: false, evaluatorPolicies: []`).
  Four changes close it, for EVERY seat and carrier, independent of the CLI's governance adapter:
  - **Worktree guard** (`worktree_guard`): for a def-driven, agent-executed unit whose phase declared
    `executes_code: false` (`WorkUnit.worktree_guarded`, plan-derived like `pre_build_scope`), the
    actor snapshots the worktree at dispatch — git TREE HASH over tracked + untracked-not-ignored
    content via a scratch index seeded from `HEAD`'s tree (`read-tree HEAD`, then `add -A`
    re-hashes every path — never copied from the real index, so no `assume-unchanged` bit can hide
    a rewrite, and never empty, so a committed path that an ignore rule matches stays tracked and
    its rewrite is seen; the real index, refs and worktree are never touched; the engine's own
    `tmp/` scratch is excluded by construction through `core.excludesFile`) plus `HEAD`, taken
    THROUGH the git directory PINNED from the
    REGISTERED repository (`<repo>/.git/worktrees/<id>`, found from the repo side — never through
    the worktree's own `.git` file, which an evaluator can redirect to a repository it controls;
    both escapes were reproduced by the independent review) — and persists it ON the unit
    (`worktree_baseline` with its `git_dir`, restart-durable); the final comparison reuses exactly
    that directory, and a baseline without the pin is unverifiable, never clean. The FINAL
    comparison is taken after everything the phase owned has run — the seat's process group killed
    on exit (the wrapped runner now spawns the seat in its own group and `killpg`s it when it
    exits, is cancelled or times out), the agent judge rendered, the repo checks run — immediately
    before the result is posted to the gate fold, so a delayed write from a backgrounded process or
    a "passing" check script that edits a tracked file is caught too. ANY path that differs, or
    a moved `HEAD`, DENIES the unit (deny-dominates, source `worktree_guard`, judged BEFORE the
    pinned diff floor that would otherwise pass a rewritten tree) and emits the new
    `evaluatorMutatedWorktree` event (`session, ord, attempt, cli, phase, beforeTree, afterTree,
    headMoved, changed[{status,path}]`). There are NO exemptions — not documentation, not a
    declared deliverable, not tool state: an evaluator's write-up belongs in its output, a phase
    whose deliverable must live in the tree is a code phase (`domain-extraction/coverage` now
    declares `executes_code: true` — it writes `coverage-report.json` for its pinned validator —
    and is therefore never guarded), and an in-tree code graph moving under a recon phase is a
    defect to surface (core#406). Fail-closed: a guarded unit whose
    outcome is missing or unverifiable is denied, never assumed clean. The guard denies; it does not
    revert — the denial names the paths, both tree ids and the one-line `git read-tree --reset -u
    <before>` restore. A human APPROVING a mutation-denied gate re-baselines the re-dispatch; a
    restart-driven redrive keeps the persisted baseline. Tool units and prose-planned runs are never
    guarded.
  - **Read-only posture for no-code phases on non-claude seats** — ONE launch boundary for every
    argv-building carrier (`execute_wrapped::apply_no_code_posture`: the wrapped one-shot runner
    AND the persistent PTY session runner), applied to the template's own tokens and the seat's
    resolved posture. Seats are recognised SOLELY by the normalised file stem of the RESOLVED
    binary — the template's argv[0] as an absolute path or looked up on `PATH`
    (`/opt/homebrew/bin/codex`, `codex.exe`) — never by the seat's registry key, so a seat NAMED
    `codex` that runs some other binary is unknown and its write grants are refused rather than
    rewritten: codex runs `--sandbox read-only` with EVERY write-capable token dropped (`--yolo`
    included — codex's alias of the bypass, which beats a later read-only sandbox)
    (every sandbox spelling rewritten, the bypass and `--full-auto` dropped, one appended when none
    was declared); pi gets `--exclude-tools edit,write` (merged into an existing denylist). A
    lever-less seat whose template or posture carries ANY recognised write grant
    (`--allow-all-tools`, `--allow-all`, `--dangerously-skip-permissions`,
    `--dangerously-bypass-approvals-and-sandbox`, `--full-auto`, `--yolo`, `--auto`,
    `--approve-all`, or codex's `--sandbox workspace-write`/`danger-full-access` spellings on an
    unrecognised seat) has the launch REFUSED before any process spawns or PTY opens (`read-only
    posture refused the launch: …`, naming the token, seat and clis.toml remedy); a lever-less seat
    with a bare posture runs, and the existing `governanceUnenforced` reason says the worktree
    guard — not the posture — is what holds the line. The governed carriers gain the matching
    **NO-CODE phase scope**: `WICKED_NO_CODE_SCOPE` on the hook subprocess,
    `BoundaryCtx::no_code_scope` on the ACP carrier — `Write`/`Edit`/`NotebookEdit` to ANYTHING in
    the worktree is refused up front for ANY `executes_code: false` phase (the pre-build scope
    keeps its documentation allowance; the no-code scope permits nothing, matching the guard). The
    persistent PTY session carrier never reuses a session across postures: an `executes_code:
    false` phase reaching a creator-opened (write-posture) session closes it and opens a fresh
    read-only one (and a code phase never inherits a read-only session), and a no-code phase's
    session is closed — its whole process group `killpg`ed, SIGTERM then an UNCONDITIONAL SIGKILL
    (a TERM-trapping, stdio-detached descendant no longer survives a teardown whose reader
    already saw EOF) — the moment its turn ends, before the guard's final snapshot, so a writer
    the seat backgrounded cannot land after the comparison. The ACP carrier, persistent per run
    too, follows the same rule: an `executes_code: false` unit never reuses the process that
    served a write turn (a fresh bridge is started), that process is killed — group and all, the
    bridge's kill handle now `killpg`s — the moment the unit ends and BEFORE `run_unit` returns,
    and every bridge teardown reaps bounded.
  - **The code-writing Creator's gate evaluates something** (`bug/fix`, `feature/build`,
    `migration/execute` — compiled defs and the shipped `workflows/*.json`): each now pins the
    built-in evidence floor, so layer 1 re-derives the diff and layer 2 has a seat DISTINCT from
    the creator judge it. Registration REFUSES an `executes_code` agent phase with no
    `validator_pin` and no `human_confirm` gate — `WorkflowDefError::GateEvaluatesNothing`, "gate
    evaluates nothing: fix — … pin the built-in evidence floor (…), a phase-specific validator, or
    gate the phase with human_confirm" — and judges the def AS AUTHORED: `carry_shadowed_pins` and
    `enforce_verified_evidence` are gone from the load path (nothing is injected or restored at
    registration), so a same-id overlay copy that dropped a shipped pin is refused exactly like a
    def that never had one and the registered built-in stands, and a `verified_evidence` phase
    with no `validator_pin` is refused by name too (`WorkflowDefError::UnverifiedEvidence`,
    "verified_evidence declared but nothing pinned: <phase>"). The shipped defs pin every gate
    explicitly, in code and in `workflows/*.json`. `workflow::ungated_code_phases(&def)` is the
    pure lint a consumer runs first. Tool phases are exempt (their exit code is their gate).
    **Coupling to note:** wicked-crew composes per-run defs (`feature-pr`, …) from a mirror of the
    shipped defs — a mirror without these pins is refused at registration until the crew release
    that carries them (wicked-crew#507) is deployed alongside this engine.
  - **Repo checks floor** (`repo_checks`): for the def's code-VERIFYING unit (`verified_evidence`
    with an `executes_code` Creator upstream — `bug/verify`, `feature/test`, `migration/verify`;
    `WorkUnit.repo_checks_floor`), the engine runs the repository's OWN checks in the worktree
    after the seat's work, off the actor thread: `package.json` `typecheck`/`lint`/`test` scripts
    (those present, in that order, via the lockfile's package manager; `npm ci`/`install` first
    when `node_modules/` is absent — ALWAYS `--ignore-scripts`) and `Cargo.toml` → `cargo test`;
    each under a 20-minute bound (15 for install), own process group, killed on exit. The checks are
    repo-controlled code and run CONTAINED: inside the worker OS write boundary
    (`validator::detect_worker_sandbox` — macOS `sandbox-exec` / Linux `bwrap`, writes confined to
    the worktree, secret dirs unreadable, network open) with an isolated `HOME`, `npm_config_cache`,
    `CARGO_HOME`, `CARGO_TARGET_DIR` and `XDG_*` under `<worktree>/tmp/wicked-checks/`
    (`RUSTUP_HOME` preserved; `npm install --no-package-lock` when the repo ships no lockfile, so no
    build artifact lands in the reviewed tree) — and a MINIMAL environment: the daemon's env is
    cleared and only `PATH`, locale, `TERM`, `USER`, the Windows shell essentials, `RUSTUP_HOME`
    and those overrides are passed, so no token, API key or `WICKED_*` variable reaches a check
    (a repo-controlled script with the network open could otherwise read them). The stdout/stderr
    drains are BOUNDED after the group kill (a `setsid`-detached descendant holding the pipe
    cannot wedge the verify unit; the tail read so far is reported); a checkout that ships `tmp`
    as a symlink is refused, never followed, when the scratch is prepared; `cargo test` runs
    `--locked` when the repo ships a `Cargo.lock`, and when it ships none the `Cargo.lock` cargo
    writes — provably the engine's own (absent at detection, after the seat was quiesced) — is
    removed after the checks and disclosed on the report (`engine_writes_removed`), so the guard
    never denies the engine's side effect. A host where NO
    write boundary can be armed (no
    `sandbox-exec`/`bwrap` — all of Windows) does NOT run the checks: the floor FAILS with
    `sandbox_error` (+ `sandbox_level: "best-effort"` and the probe's reason) and the gate denies —
    repo-controlled scripts never run unsandboxed. Detection is fail-closed: an unreadable or
    malformed `package.json`, or a symlinked manifest/lockfile/`node_modules`, FAILS the floor with
    the reason — every probe `lstat`s the entry, opens it `O_NOFOLLOW`, and `fstat`s the OPENED
    descriptor (regular file, same device + inode) before a byte is read, so there is no
    lstat-then-open window — only a repo with no manifest at all is a disclosed
    vacuous pass (`checks: []`, `passed: true`). Exit code, duration and 4 KiB stdout/stderr TAILS
    ride the new `repoChecksEvaluated` event (`session, ord, attempt, passed, criterion,
    checks[{name, argv, source, exitCode, timedOut, spawnError, durationMs, stdoutTail,
    stderrTail}], skipped`) and the unit record (`repo_checks`); a non-zero exit, timeout or
    unspawnable command DENIES (source `repo_checks`), stopping at the first failure.
    `gateEvaluated.hasDeterministicFloor` is now true when EITHER instrument ran and `criterion`
    names both (`; `-joined); `deterministicPass` covers both. Checks are not run over a tree the
    guard's first look already caught being rewritten. `Command::ApplyStepResult` and the bus
    `task.completed` payload carry the new `UnitEvidence {worktree_guard, repo_checks}`
    (serde-default; a pre-evidence payload folds a GUARDED unit closed).
  Tests: an evaluator whose fake seat edits a file is denied with the path listed and the event
  emitted (real repo + worktree, through the actor); a PASSING `npm test` that appends to a tracked
  file is caught by the final comparison; a backgrounded writer dies with the seat's process group;
  nothing is exempt — a documentation file, a declared deliverable and tool state all deny; a
  code phase with no pin is refused at registration ("gate evaluates nothing: fix"), a same-id
  drop-in that drops a shipped pin is refused and the built-in stands, `verified_evidence` without
  a pin is refused; the floor captures a failing `cargo test` (exit 101 + the assertion text in
  the tail) and a failing `npm test` (exit 3); a check that writes outside the worktree fails the
  floor and never lands (where the host has a sandbox tool), and an injected best-effort probe
  makes the floor fail closed and run NOTHING; a malformed or symlinked manifest fails the floor by
  name; the codex argv for a no-code phase is `--sandbox read-only` by the RESOLVED binary's stem
  (bare name on `PATH`, absolute path) — never by key, a `codex`-keyed seat on another binary is
  refused — on both carriers; a write-capable lever-less seat is refused before launch on both
  carriers; a creator's PTY session is never reused by the evaluator that follows (fresh read-only
  session, closed with its process group when its turn ends — a backgrounded writer never lands).
  `wicked-core-ts` pins both new wire shapes and documents them in `CoreEventJson`; its
  `package-lock.json` now pins the five platform packages to the published 0.7.17 artifacts
  (`npm ci` on current npm refuses lock entries without a version — the types-test step).
- **Seat selection honours skill portability (#401)** — distribution narrows a unit's candidate
  seats to what its skills admit BEFORE the council votes: a unit whose `skill_ref` (or a
  transitive mandate) is `portable: false` in the handed snapshot — or whose root is the
  Claude-only live-cache fallback — is seated only on a claude seat (both carriers; one candidate
  takes the truthful 1-of-1 path, no ballot), and evaluator ≠ creator never moves such a unit
  onto a seat that cannot take it. A roster with NO eligible seat is refused at plan time, before
  the first unit does any work (`SkillsError::NoEligibleSeat`, naming the skill, its portability,
  the seat kind required and the roster) — never a council pick the ladder then refuses by name
  mid-run. `UnitDistributed` gains an additive `seatConstraint` (`null` when unconstrained;
  `routingMethod` and its fields read as before), mirrored in `wicked-core-ts`'s `CoreEventJson`
  doc. Portable skills, skill-free units, tool units and a run with no resolvable root route
  exactly as before (the launch admission stays the enforcer). Live evidence (2026-09-09): a
  `capture-learnings` run carrying `wicked-garden-repo-learn` (`portable: false`) was routed
  unit 1 → copilot, refused correctly, escalated, and could only be cancelled. Seat eligibility is
  read off the SAME resolutions the carriers execute — `acp_runner::acp_seat_identity` (the merged
  registry record by key, `clis.toml` overrides included) and `execute_wrapped::wrapped_seat_identity`
  (the launch template) — never the roster record's own fields, so a seat that passes routing as
  claude cannot run as anything else; `wicked-core-ts` declares `UnitDistributedEventJson`
  (literal `type`, `seatConstraint: string | null`) with compile-time assertions
  (`types-test/`, `npm run typecheck`) and a cargo lockstep test over `index.d.ts` that reads a
  CRLF checkout as LF; `finalize-dts.mjs` normalizes `index.d.ts` to LF, and `.gitattributes` pins
  the binding's hand-authored files to `eol=lf`. Every test that drives the wrapped/ACP exec path
  or a seat resolution now holds `test_env::ENV_LOCK` (audited).
- **Skills snapshot on both worker paths (#396)** — the engine consumes one skills input,
  `WICKED_SKILLS_SNAPSHOT` (the ABSOLUTE path of a crew-published, immutable garden-shaped plugin
  root; pinned to its canonical real path — relative paths and symlinks at ANY component, the last
  included, are config errors: crew resolves `current` before the handoff, see review pass 6), and hands it to each
  worker through the mechanism its CLI has, copying nothing: Claude over ACP gets it in
  `session/new` as `_meta.claudeCode.options.plugins = [{type:"local", path}]` (merged into the
  existing options) and the snapshot is BOUND to the cached session — every later turn of that
  session prompts, admits, read-widens and reports against the generation it was opened with, never
  a re-resolved `current`; wrapped Claude gets exactly one `--plugin-dir <snapshot>`, and any
  `--plugin-dir` a `clis.toml` template carries is stripped ALWAYS (snapshot or not) with a logged
  notice — a template is not a skills input. The snapshot joins the READ roots on both governance
  carriers (never a write root). **The worker Read fence over crew's state home is an explicit,
  tested denylist (design v3.1 §1)**: the snapshot lives under crew's one storage root
  (`~/.wicked-crew/skills/snapshots/<gen>/`), which the fence denies and whose deny would beat any
  allow, so when the handed snapshot sits exactly in that read slot the state home's blanket
  `Read(…/**)` is replaced by the STATIC rules of the state-home registry
  (`tests/fixtures/state-home-subtrees.json`, embedded via `include_str!` in `state_home.rs` and
  mirrored by crew) — one rule per registered top-level entry (`core.db*`, `bus.db*`, `daemon-*`,
  `audit.log`, `evals/**`, `project-graphs/**`, `interactive-*` …) and one per denied child of the
  skills root (`baseline/**`, `effective/**`, `manifest.json`, `current`, `.uv-cache/**`,
  `snapshots/.staging-*/**`, `snapshots/.tmp-*/**`); `Edit`/`Write` keep the blanket. Fail closed,
  never widen: no runtime listing builds a rule; the launch-time listing only REFUSES — a top-level
  entry (or a child of `skills/` other than the read slot) the registry does not classify fails
  admission by name (`fence_check`), and a snapshot under the state home outside the slot or under
  any other fenced directory is a config error naming both paths. Documented residuals: an entry
  created under the state home while a session runs is fenced at the next launch (crew is that
  directory's only writer); a generation published while a session runs is readable by that
  session until its next launch (v3.3 — see review pass 4 below; sibling generations are DENIED). The
  published index is VERIFIED at load (every component from the root down — `.claude-plugin/`,
  `plugin.json`, `snapshot.json`, `skills/`, each skill directory, each `SKILL.md` — is lstat-checked
  not to be a symlink and read without following one (`O_NOFOLLOW` on unix); a `skills -> /outside`
  link is refused at `skills`; `portable` is required; all defects are listed in one error); the
  live-cache fallback skips a nameless `SKILL.md` with a `skills.notice` instead of deriving an
  identity. Admission judges EXISTENCE plan-wide (the run's `skill_ref`s via
  `StepInput.required_skills`, expanded through transitive frontmatter/index `mandates`; a missing
  skill of ANY family is refused by name — no family is exempt, the snapshot is the worker's only
  skills source) and INVOCABILITY per seat (v3.1 §5: only the skills THIS unit's seat invokes are
  judged — a NESTED skill is refused for a Claude seat, since Claude Code discovers plugin skills one
  directory deep and names them by directory (verified against the live roster: 92/92 top-level
  garden dirs, 0/50 nested), a `portable: false` skill for every non-Claude seat — so a Codex unit
  is not refused because a Claude unit elsewhere needs a non-portable skill, nor a Claude unit
  because a mirror seat uses a nested one). **Design v3.2: skills reach a non-Claude seat ONLY
  through a per-launch, wicked-owned lever, decided off the binary the launch actually runs** —
  pi: `--no-skills` + one `--skill <snapshot>/skills/<dir>` per portable skill; copilot:
  `--add-dir <snapshot>/views/copilot` (crew publishes that view; a generation without one has no
  copilot lever); opencode 1.17: `OPENCODE_CONFIG_CONTENT.skills.paths` composed WITH the seat's
  governance content (verified in the installed binary); codex 0.153 and any ACP bridge that is a
  separate program (`pi-acp`, `codex-acp`): no lever. No lever ⇒ no skills, never a side channel: a
  unit that invokes a skill on such a seat is REFUSED naming the skill and the reason
  (`SkillsError::NoLever`), and nothing wicked does writes into `~/.codex`, `~/.pi`, `~/.copilot`,
  `~/.config/opencode` or `~/.claude` (pinned by a test that launches every seat against fake copies
  of those trees). The skill directive is CLI-aware (`wicked-garden:<top-level dir>` + the Skill-tool
  clause for Claude; the mirrored frontmatter name, no Skill-tool clause, for a seat with a lever;
  a "NOT loaded" form for a seat without one). **Exactly one input (v3.1 §2)**: `WICKED_SKILLS_SNAPSHOT`
  unset → the live installed plugin cache with a `skills.fallback` log (never the hand copy; the
  fallback sits inside the `~/.claude` fence and says so with a notice); set-but-EMPTY or invalid →
  config error; a final-component link (`current`, dangling or not) is a config error naming its
  target. `WICKED_SKILLS_CURRENT` is withdrawn — crew resolves `current` and passes the
  concrete generation. **Session-specific ACP configuration (v3.1 §3)**: the shared worker-home
  `settings.json` carries only the launch-independent fence (every fenced directory except the
  state home), written atomically; each session's fence rides its own `session/new`
  `_meta.claudeCode.options` (`disallowedTools`, merged by the bridge; `settings` = a per-session
  file at `<worker home>/sessions/<run_id>-<cli_key>/settings.json`, created fresh per launch,
  tmp+rename, reaped with the run) — never a shared mutable file two launches can race on.
  **Cached session first (v3.1 §4)**: a cached ACP session is admitted against the snapshot it was
  opened with (`proc.skills`) BEFORE any ambient resolution; only a fresh session resolves
  `current` — so a `current` that moves to a generation dropping a skill the pinned one has does
  not refuse the cached session's next turn. New `CoreEvent::SkillsSnapshotHanded`
  (`skillsSnapshotHanded`: session/ord/attempt/path/cli/gen/contentHash/root/source) reports the
  generation each launch used (every seat with a delivery, not only Claude) so crew can reap old
  generations safely. Tests: env mutation across the crate serializes on one crate-wide lock; the
  ladder's tests compare paths as `Path`s (the Windows separator-spelling failure); two-generation
  concurrency is exercised with barrier-released threads on both carriers, reading the per-session
  settings files the fake bridge received. **Review pass 3 (codex round 3 on #399):** the fence
  follows the ACTUAL state home — derived from the snapshot's own path
  (`<state home>/skills/snapshots/<gen>`, three components up; `state_home::of_snapshot`) — in
  round 3 also required to agree with an explicit `WICKED_CREW_STATE_HOME` when the daemon passed
  one (crew#480); that companion variable is RETIRED in review pass 6 (design v3.4 §2) — never from a `.wicked-crew`
  basename, so a scratch daemon's `/private/tmp/crew-state` has ITS sibling stores classified and
  fenced by the registry (unclassified ⇒ refused by name) while the default `~/.wicked-crew` keeps
  its blanket; a snapshot without that shape is a config error at load. The copilot view is
  VERIFIED at admission: `views`, `views/copilot`, `.github`, `.github/skills`, each required
  skill's dir and `SKILL.md` are lstat-walked (a symlink anywhere ⇒ config error, even for a unit
  invoking nothing — the launch would still `--add-dir` it), and every skill the seat invokes must
  be present in the view with a matching frontmatter `name` — an empty or partial view ⇒
  `SkillsError::Missing` naming the skills. Per-session ACP settings are collision-free: each
  launch gets `<worker home>/sessions/<run>-<cli>-<pid>-<seq>/` via an exclusive `create_dir`
  (EEXIST ⇒ a fresh suffix; never removing another launch's directory), the owning `AcpProcess`
  reaps only its own directory on drop, and ids that sanitize alike (`campaign:one` /
  `campaign_one`) cannot collide. A malformed `OPENCODE_CONFIG_CONTENT` (not a JSON object, or a
  `skills`/`skills.paths` that cannot take the paths) FAILS the launch on both carriers
  (`SkillsError::LeverConfig`, the unit refused by name — never composed onto a bare document);
  the ACP carrier refuses before spawning rather than falling back. Directory levers (pi
  `--skill`, opencode `skills.paths`, scanned recursively) never deliver a portable parent whose
  directory nests a non-portable skill — its portable descendants are delivered on their own paths
  and a non-Claude unit invoking the parent is refused (`SkillsError::NestsNonPortable`, parent and
  child named). Frontmatter is parsed with YAML semantics (`serde_yaml`): `name: x # comment` is
  `x`, `mandates: [a, b] # comment` is two mandates, quoted scalars/block lists/flow lists all
  read; an unterminated flow list, a tab in indentation, an unterminated block or a non-string
  `name` is a config error naming the file (the live walk skips it with a notice). The Windows
  clippy `unused_mut` in `private_dir` is gone (`private_dir_builder` has one body per `cfg`).
  Live evidence is now POSITIVE INVOCATION on both carriers, `#[ignore]`d and opt-in
  (`WICKED_SKILLS_LIVE_TEST=1`): `tests/skills_live.rs` launches the real `claude --plugin-dir
  <fixture>` with the unit's `skill_ref` set and asserts exit `Ok` plus the fixture skill's unique
  marker in the output; `acp_runner::tests::the_real_acp_bridge_…` drives the real
  `claude-agent-acp` through the real `AcpStepRunner` (`session/new` with the plugins option, then
  the prompt) and asserts the same marker in the streamed output. **Review pass 4 (codex round 4
  on #399; design amendment v3.3):** the handed generation is the ONLY readable path under the state
  home — `skills/snapshots/` is the one directory listed at launch to BUILD rules, one deny per
  sibling entry (every other generation, every `.staging-*`/`.tmp-*` entry; in addition to the
  static registry rules), failing closed on an unlistable slot or an entry that is neither a
  generation directory (a real directory named by decimal digits, as crew publishes them) nor a
  recognised staging name — round 3 left every sibling generation readable, which the fence test
  now asserts the opposite of; residual: a generation published while a session runs is readable by
  that session until its next launch. Path hygiene everywhere a persisted spelling is joined (v3.3
  §3): an index entry's `name` (joined onto the copilot view) and `dir` (onto `skills/`) and every
  view entry must be safe relative segments — no absolute, drive (`C:/x`), verbatim/UNC (`\\?\…`,
  any backslash), `.`/`..` or extra separators — refused at index verification, all defects listed;
  after every join the lstat-walked path must also canonicalize INSIDE its root before it is read.
  The copilot view is validated as a WHOLE tree (v3.3 §2): every entry of `views/copilot/.github/skills/`
  must be an indexed PORTABLE skill whose `SKILL.md` name matches, no symlink anywhere below the
  view, no stray file, no unindexed or non-portable entry, no Claude-only child nested inside a
  copy — each refuses the launch by name as a config error, whether or not the unit invokes a skill
  (the launch `--add-dir`s the whole view). The recursive-nesting restriction
  (`SkillsError::NestsNonPortable`) applies only to the levers that hand over ORIGINAL directories
  (pi `--skill`, opencode `skills.paths`); copilot is judged on its published view (a copy that
  excludes the non-portable child admits the parent), and a lever-less seat gets `NoLever`. ONE
  admission policy for fresh and cached ACP sessions (`skills_snapshot::admit_turn`): a cached
  session is judged against its pinned generation (the round-4 rule that the inherit-config escape
  hatch bypassed admission is reversed in review pass 6 — the hatch bypasses nothing). The shared
  worker-home settings writer's temp files are `settings.json.<pid>.<seq>.tmp`
  and the sweep removes only THIS process's leftovers — never another engine process's in-flight
  temp, whose rename it would otherwise race. Windows CI: the acp_runner test scratch helper is
  platform-independent (a non-`cfg(unix)` test used a `cfg(unix)` helper and the lib tests did not
  compile). **Review pass 5 (codex round 5 on #399):** the live-cache FALLBACK root is contained
  before it is traversed — `root` and `root/skills` are lstat-checked (no symlink component) and
  every indexed entry must canonicalize inside the root — so a `skills -> /outside` link in the
  installed plugin is REFUSED as a fallback (`SkillsError::Fallback`, naming the root), never
  indexed (round 4 lstat-checked only the children and handed an external tree's paths to
  pi/opencode); enumeration errors in the live walk propagate instead of reading as "no skills".
  The copilot view is enumerated from `views/copilot` ITSELF: it may hold exactly `.github`, which
  may hold exactly `skills`; any other file, directory or symlink at either level
  (`views/copilot/leak`, `.github/copilot-instructions.md`, `.github/workflows`) refuses the launch
  by name, since the whole directory is what `--add-dir` delivers (round 4 started at
  `.github/skills`). A cached ACP session that was opened WITHOUT a snapshot (`proc.skills =
  None`, no root on the ladder then) is told apart from a fresh launch (`skills_snapshot::Turn::
  {Fresh, Cached(Option<_>)}`): a skill-bearing turn on it is REFUSED (`SkillsError::NotDelivered`,
  naming the skills and advising a fresh session) instead of admitted off the ambient configuration
  — the plugin reaches a session only at `session/new`, so round 4 admitted such a turn, sent no
  handshake and still generated the invocation directive; a skill-free turn on it still runs, and a
  fresh session under the now-available snapshot is handed it. The shared worker-home
  `settings.json` is REPLACED, never unlinked first: the pid/seq temp is `rename`d over the target
  (atomic; a planted link is replaced as a link), so a concurrent reader in another engine process
  or a running CLI sees the previous or the new file and never none, and a failed write leaves the
  previous content — only a planted non-file, non-link entry (a directory) is cleared beforehand.
  Test hygiene: every test reading the inherit-config escape hatch or HOME through
  `inject_isolation_flags`/`deny_rules` now holds the crate-wide env lock (read side) — the
  round-4 plugin-flag regression raced the ACP test pinning `WICKED_WORKER_INHERIT_OPERATOR_CONFIG`
  — and the Unix-only recording-bridge helpers (`EnvPin`, `ledger_entries`) are `#[cfg(unix)]`, which
  is what failed the round-4 Windows clippy job (`dead_code` under `-D warnings`). **Review pass 6
  (codex round 6 on #399; design amendment v3.4 §2):** the engine input is EXACTLY ONE variable —
  `WICKED_CREW_STATE_HOME` (round 4's "passed alongside" state home) is RETIRED and not read
  anywhere; the state home is derived from `WICKED_SKILLS_SNAPSHOT`'s fixed layout alone
  (`<state home>/skills/snapshots/<gen>`: parent literally `snapshots`, grandparent literally
  `skills`, else a config error naming the path; the subtree registry fixture is unchanged;
  documented residual: a custom state home is fenced only through a snapshot handed from it —
  crew#480's `engine-env.ts` stops exporting the variable). The inherit-config escape hatch
  bypasses NOTHING of the skills contract: admission runs under it unchanged (an invalid explicit
  snapshot is a launch error, a missing required skill a refusal by name, a cached session that
  never received a plugin still refuses a skill turn), the snapshot is still handed
  (`--plugin-dir` / `session/new` plugins) and a template `--plugin-dir` is still stripped with a
  notice — the hatch decides only whether the operator's ambient configuration is inherited IN
  ADDITION (the isolation flags / the engine-minted worker home are what it withholds). EVERY
  component of the snapshot path, the LAST included, must be a real directory: a handed `current`
  link (dangling or not) is a config error naming the link, its target and the real path to pass
  — crew resolves `current` before the handoff, so a fresh launch can never change generation
  between two units of one run. Snapshot IDENTITY is verified: `snapshot.json.gen` must equal the
  generation directory's name (numerically — crew zero-pads the directory), the directory must be
  a generation name, `contentHash` and `gardenSource` (`{kind, path, plugin_version, baseline}`,
  crew's field names) are REQUIRED, and the generation the engine REPORTS (`skills.snapshot gen=`,
  `SkillsSnapshotHanded.gen`) is the verified directory name, never the index's unverified claim;
  a skill is keyed by its frontmatter `name` ONLY — an index `name` that is not the path-derived
  name (`wicked-garden-<dir joined by ->`) is a load-time defect naming both, never an alias
  (rounds 1–5 resolved a ref by the derived name too). The state-home fence checks each
  classified top-level entry's ACTUAL kind (lstat) against the registry's declared kind — a
  directory named `audit.log` or `daemon-x`, a file named `evals`, a symlink of any classified
  name (`skills`, `audit.log`) — and refuses the launch naming the entry, since the rule emitted
  follows the declared kind and would otherwise leave the entry uncovered. The run-wide skills
  EXISTENCE admission runs before the FIRST unit of ANY kind: a TOOL-COMMAND unit is admitted
  (`skills_snapshot::admit_plan`, off the actor thread, same ladder and refusal shape) before its
  command executes, so a run whose later agent unit names a missing skill fails at unit 1 without
  the command mutating anything (`tests/skills_plan_admission.rs` drives a real `Core`). Both
  carriers have DETERMINISTIC, normally-executed, no-network integration coverage: wrapped — a
  fake `claude` first on PATH recording its argv, a REGISTRY seat whose template carries the
  stop-gap `--plugin-dir`, exactly one `--plugin-dir` (the snapshot) with the registry's stripped,
  with and without the hatch; ACP — the recording bridge (stdio JSON-RPC echoing `session/new`)
  through the real `AcpStepRunner`, `_meta.claudeCode.options.plugins == [{type: local, path}]`
  merged beside `disallowedTools` and `settings`; the live `#[ignore]` tests remain opt-in extras.
  **Review pass 7 (CI on pass 6 + Copilot):** the loader reads a snapshot row's `dir` as crew
  writes it — PLUGIN-relative, `skills/<dir>` (crew's row validator requires the prefix) — and
  strips the prefix for the engine's under-`skills/` key; a row without it is a config error
  naming crew's spelling (rounds 1–6 read the field as already relative to `skills/`, so a real
  generation would have failed to load at its first skill — found while building the hermetic
  e2e fixture). `tests/domain_extraction_e2e.rs` is hermetic: `setup` publishes a crew-shaped
  fixture generation (`tests/support/skills_snapshot_fixture.rs`: gen == directory, 64-hex
  `contentHash`, `gardenSource`, `venv`, rows with `dir: skills/<…>`/`portable`/`nested`, the
  `views` block, `skills/<dir>/SKILL.md` per referenced name) under a canonical per-process
  temp state home and hands it via `WICKED_SKILLS_SNAPSHOT` in its set-once block — the runs
  passed locally only because the ladder's fallback found the developer's installed garden, an
  ambient dependency a hermetic CI runner does not have — and both governed-run tests assert from
  the run's events that generation `000001` was the one admitted: a TOOL-COMMAND unit's
  plan-wide admission now reports the verified generation it judged the plan by as
  `SkillsSnapshotHanded { path: "tool_cmd", cli: "tool" }` (crew's ledger pins the generation
  for the session from its first unit; `admit_plan` returns the admitted root). Copilot:
  `attach_skills_plugin` de-duplicates by canonical path (the same snapshot already in
  `plugins` — identical or another spelling of the same real directory — gains no second entry;
  the ACP twin of the single `--plugin-dir`); `parse_registry` refuses a non-string
  `denied_children` entry or a non-array `denied_children` (never a silently narrower fence);
  `tests/skills_live.rs` pins its variables with an RAII guard restored on panic;
  `PersistentStepRunner::exec_turn` resolves the session invocation ONCE and passes it to both
  the argv and the skill form (the docstring's single-resolution guarantee now holds by
  construction). **Review pass 8 (windows CI on pass 7):** the integration tests compare the
  generation an engine refusal/event names by canonical IDENTITY (`names_generation`,
  `refused_snapshot_path` in `tests/support/skills_snapshot_fixture.rs`), never by spelling — the
  windows runner's `temp_dir()` (an 8.3 short name) and `canonicalize` (which keeps the `\\?\`
  verbatim prefix) spell one directory differently from the engine's `\\?\`-free canonical form.
  **Review pass 9 (codex round 8 REJECT + windows CI on pass 8):** worker isolation is MANDATORY
  — a registry template that states `--setting-sources` or `--permission-mode` (either spelling)
  is a config error naming the template and the flag (`isolation_refusal`; rounds 1–7 deferred to
  it), a template's own `--disallowedTools` is UNIONED into the engine's single deny flag, and the
  deny fence is injected even under the inherit-config hatch (which withholds only the two
  scope/mode flags) — on both carriers (ACP: `disallowedTools` rides the frame under the hatch;
  `settingSources: ["project","local"]` is SET on every non-hatch `session/new`, the ACP analog
  of `--setting-sources`). Every `--plugin-dir` in the BUILT argv (placeholders expanded) is
  stripped except the prompt token, and exactly one (the snapshot) is asserted, else refused.
  `.venv` containment: every component of `<state_home>/skills/baseline/<64-hex>/.venv` is
  lstat-checked (no link but the snapshot-root `.venv` itself), the link's target is resolved
  lexically (crew's relative spelling) and must END exactly at `<64-hex>/.venv`; the state-home
  fence refuses any symlink among the skills root's children except `current`, and requires the
  read slot to be a real directory. The live-cache FALLBACK gets the same fail-closed whole-tree
  containment as a published generation (any symlink, an unreadable/non-UTF-8/nameless
  `SKILL.md`, a link under the support tree ⇒ `Ladder::Failed` with the reason; `SkillsError::
  Fallback` is gone). The engine's OWN operational state home — the canonical parent of the
  database it was spawned on (crew's `stateHomeOfDb`; no environment input, v3.4 §2 stands) — is
  fenced on EVERY launch (blanket without a snapshot, registry with one from it) and kept out of
  the shared worker-home file: `AcpStepRunner::new_for_store` / `WrappedCliStepRunner::
  with_tx_for_store` carry it; `admit_turn`/`fence_check`/`deny_rules` take it. The persistent
  PTY carrier REFUSES skill-bearing units by name (`SkillsError::CarrierWithoutSkills`) and never
  emits a directive (ADJUDICATED: it has no snapshot lever). The two live `#[ignore]` tests use
  ISOLATED state (`WICKED_SKILLS_LIVE_CLAUDE_CONFIG_DIR`, `WICKED_SKILLS_LIVE_WORKER_HOME` —
  refused when they resolve to the operator's real dirs), and the load+invoke proof stays
  adjudicated to the integrated functional test. Windows CI: the plan-admission test's tool
  command is spelled for `cmd.exe` (no `\\?\` verbatim prefix). **Review pass 10 (windows clippy
  on pass 9 + crew fixture mirror, v3.5 §2 + codex round 9 REJECT):** the worker fence FAILS
  CLOSED on a protected directory the rule syntax cannot spell — a comma, a POSIX backslash, a
  non-UTF-8 component ⇒ the launch is refused naming the directory and the character, on the
  argv, in the settings file, in the shared worker-home file, and under the inherit hatch (rounds
  1–8 logged and skipped it). The state-home registry is crew's fixture byte for byte: every
  settled AND transient name the store can create under `skills/` (`.staging-*`,
  `manifest.json.tmp-*`, `refused/`, `snapshots/.staging-*`, `snapshots/.tmp-current-*`) with its
  declared kind (`denied_children_kinds`, required to cover the children exactly); the launch-time
  listing of the skills root and of the read slot classifies each child by pattern AND lstat kind
  (a `current` that is a directory, a `.staging-*` that is a file, a `.tmp-current-*` that is not
  a link, an unknown name ⇒ refused; a parked publish's transients ⇒ admitted and denied). A
  set-but-empty `WICKED_SKILLS_SNAPSHOT` stays a config error naming the variable (v3.5 §4). The
  persistent PTY carrier refuses PLAN-WIDE: a run with any skill-bearing unit is refused at its
  first unit (`StepInput::required_skills`), before any session opens. ACP cleanup never swallows
  errors (a failed session-dir removal is logged; an unlistable worker home is an error). Documented
  residual (ADJUDICATED): codex has no lever and no engine-minted worker home — it runs under the
  operator's own `~/.codex`, which v3.2 forbids touching — so "no lever ⇒ no skills" means wicked
  delivers nothing and refuses skill-bearing codex units by name; `CODEX_HOME` isolation is
  core#400. Windows: the two test-module wrappers used only by Unix tests are `#[cfg(unix)]`, and
  the cfg audit ignores path-qualified and commented mentions (it had missed exactly those two).
  **Review pass 11 (confirmation review, one wire mismatch + one Copilot thread):** the snapshot's
  `.venv` link is BOUND to its metadata as crew's `verifyCurrent` binds it — the link's `<64-hex>`
  must equal `snapshot.json.gardenSource.baseline` (a link into another, equally valid baseline
  env is refused naming both hashes), the link may exist only when `snapshot.json.venv` is
  `synced` (present while `skipped`/`pending`/`failed` ⇒ refused), and a `synced` generation
  without the link is refused too; `gardenSource.baseline` must be a sha256 content hash and
  `venv` one of crew's four states, both required at load (`SkillsSnapshot::{baseline, venv}`).
  The gate-hook wiring audit matches the stable prefix of the `assemble_read_roots` call, not
  rustfmt's trailing comma. **Review pass 12 (one Copilot thread):** every containment and
  identity comparison in the worker fence goes through ONE canonical spelling
  (`state_home::canonical_spelling`: canonicalize + the Windows `\\?\` verbatim prefix dropped)
  and a whole-component prefix check (`under_spelled`) — `base_under` compared a simplified
  snapshot root against an UNSIMPLIFIED canonical denied directory, so on Windows a root under a
  denied directory could escape and `fence_check` failed to refuse (fail-open on that OS only);
  the `.venv` link's absolute target is simplified before its lexical check too. Unit-tested with
  Windows-shaped spellings on every OS.
- **Operator-authored `effect` in markdown steering rules + eval rule coverage (#395, #394).**
  The markdown doc lane gains the enforcement half of a steering rule: a frontmatter
  `effect: deny|warn|allow` key (rides onto every rule the doc mints) plus per-rule `effect:`
  and `trigger: <regex>` continuation directives, so an operator can author a rule the gate
  actually fires — until now no operator-facing path yielded an effect, every doc rule landed
  recall-only, and evals (which credit only `deny` firings) measured exactly the corpus's
  good/bad split. Absent the key nothing changes (every existing doc stays recall-only);
  INV-S3 is surfaced at parse with the doc + rule (`effect` without `applies_to`, malformed
  trigger regex, `trigger:` on an effect-less rule). `EvalReport` gains `rule_coverage`
  `{ exercised, unexercised: [{rule_id, steering_type}], recall_only, per_type }` — the
  decide-lane rules eligible for the run (narrowed by `--type`) that some sample fired vs.
  none did (the second blind spot: a rule no sample exercises produced no row and was
  invisible to `summary.gaps`), plus the count of effect-less rules the eval structurally
  cannot measure. `rules eval` prints the block and warns when nothing is decide-lane. Public
  wire shape change (additive) — crew/studio consume it via the next core-ts release.
  `rules eval --corpus` (and `--import <name> <path>`) now also take ONE corpus `*.json` file
  (the documented `{name, samples}` shape, a bare array, or a sample) so a script-derived
  corpus replays against a scratch store without an import (`CorpusSource::File`).
- **Wrapped units see their prior context; ASSUMPTION markers are anchored; `unitDispatched.baseSkill`
  says whether the discipline was handed (DES-L4 PR-⑥; core #470 / F-RC1-094, F-RC1-096, #479).**
  The ACP carrier injected a `depends_on` unit's prior-phase outputs as text blocks behind a
  FINDING-024 preamble, but the wrapped (argv) carrier's `unit_prompt` read `prior_outputs` nowhere —
  a pi/codex reviewer or creator saw no findings to act on. The preamble is now ONE const
  (`PRIOR_CONTEXT_PREAMBLE`, read by both carriers) and the wrapped exec prepends it plus the
  `<label>\n<output>` blocks to the argv prompt (empty when the unit has none; the pty composer is
  unreachable in production and untouched); each block's output is clipped like the evaluator's review
  target (`clip_review_target`, 24 KiB head + 24 KiB tail, elision marked) so the argv prompt stays
  under Linux's 128 KiB per-argument cap (E2BIG) after verbose creators. `assumptions::parse` anchors the marker after the list /
  quote gutters (`strip_prefix`, not `find`): a token quoted mid-sentence is prose, no longer a
  malformed record. `BaseSkill` gains `handed: bool` — the seat's CLI has a per-launch skills lever
  and intake proved the admitted generation holds the skill — derived at dispatch from BOTH carriers' seat identities
  (`acp_seat_identity` / `wrapped_seat_identity`; only their agreement reads `true`); additive on the wire (**core-ts** `index.d.ts` doc regenerated once through
  `scripts/finalize-dts.mjs`; api-types 0.38.0 already types `BaseSkill.handed?`).

- **The fold reads the evaluator's OWN verdict; a missing or non-PASS `VERDICT:` line denies INTO
  THE HUMAN GATE, never `sessionFailed` (DES-L1 PR-1A, D-9; core #488, F-RC1-131; des-adjudicated
  §4.1).** A reviewer wrote `VERDICT: FAIL` and the run shipped the tree: the only verdict parser
  was the layer-2 judge's over the CREATOR's cold output, and nothing read the Evaluator-role
  unit's own words. `apply_and_finish_unit` now parses the unit's output for every Evaluator AGENT
  unit (`PhaseRole::Evaluator`, no `tool_cmd`, not engine-internal — the same predicate as the
  `EVALUATOR_VERDICT_CONVENTION` line `skill_prompt` hands the seat): after trim and leading
  decoration, the LAST line whose first token splits on `:`/`=` into `VERDICT` decides, `PASS` is
  the only pass, no alias table — `FAIL`, `CONDITIONAL`, any other token, a bare head and NO line
  all deny as `UnitDenial{source: "evaluator_verdict"}` through the existing `escalate_denied_unit`
  → `gateEscalated{condition: "verdict_not_pass", denialSource: "evaluator_verdict",
  verdictSummary: <findings>}` → `awaitingHuman{gateKind: "escalation"}`. The slot sits after the
  deterministic floors and before the judge, so the reviewer's findings name the gate when both
  deny. `gateEvaluated` gains `evaluatorVerdict: string | null` (additive; the decisive token, null
  when the layer did not read the unit or the evaluator wrote no line — then the denial is the
  twin). The generic verdict-gate prompt names its three arms (retry · request changes · reject).
  The deterministic stub (`StubStepRunner` and the legacy sync path — one `stub_output` emitter)
  closes an Evaluator unit with `VERDICT: PASS` so stub-engine runs do not park.
- **The gate gains `request_changes` and `amendScope: creator`; attempts mint from each unit's own
  history; the deliver frame reads the verify floor (DES-L1 PR-1B; core #459, #465; des-adjudicated
  §4.7; L1↔L2 contract).** At a NOT-PASS review the operator's only answers were retry-the-same-review
  or cancel. `HumanDecision` gains `RequestChanges { note }`: the run rewinds to the most recent
  creator before the gated unit (or the cursor when it is one) — every unit from it on loses its
  worktree baseline / mutation and its denial (a stale baseline would make the re-run evaluator
  restore the OLD tree), the creator goes `Distributed` with `rework_of = <review ord>`, later units
  `Pending`, the cursor moves there at a fresh attempt, `verified_tree` is cleared, and the creator
  re-runs with the REJECTED review in its prior-context block (`[review — unit N — requested
  changes]`; ACP today, wrapped under L4 ⑥, the pty seat sees the marker + note). The description
  carries only a ≤ 160 B single-line marker that REPLACES its predecessor (` (requested changes
  r<n>: <head>)`); the full findings + note ride `unitReworkAmended{scope: "request_changes"}`. No
  creator before the gate ⇒ an error naming the remedy (approve = retry, or reject). `Approve` gains
  `amend_scope` (`cursor` = today | `creator` = the first creator phase at/after the cursor, so an
  intake steer lands on the phase that implements); an amendment the target already carries is not
  appended twice. `unitReworkAmended` gains `scope: cursor | creator | request_changes` (additive).
  Additive `WorkUnit.last_attempt` (written at the fold) and `rework_of` (cleared on approve); the
  advance and the crash redrive mint `next_attempt` / `redrive_attempt` from the unit's own history —
  a re-run never reuses a `(run, unit, attempt)` key, a never-run unit stays at attempt 0, and the
  redrive moves past the key the crash interrupted. The dead-seat gate prompt says "never seated"
  for a unit that never ran (L3's clause). core-ts `confirmGate(runId, approve, amend?, action?,
  amendScope?)` — absent `action` = today's mapping; a disagreement rejects before the engine is
  asked. The deliver TOOL unit's `repoChecksEvaluated.floor` reads `verify` (was `creator`).
  Reject = cancel is unchanged (D-2). Real-engine journey test: FAIL review → gate → request changes
  → creator re-runs at attempt 1 with the review in context → review re-runs at attempt 1 → PASS →
  completed.
- **Amendment scoping proven end to end; `unitReworkAmended.scope` renders the arm (DES-L1 PR-1C;
  core #465).** A steer approved with `amendScope: creator` at a read-only unit's gate lands on the
  first creator phase ONLY: the read-only cursor is dispatched with its own description, no unit's
  prior-context block ever carries the steer (the engine hands OUTPUTS, never descriptions), and
  exactly one `unitReworkAmended{ord: <creator>, scope: "creator"}` fires — a real-engine journey
  pins it, beside the control that today's default (absent `amendScope` = `cursor`) still lands the
  steer on the read-only cursor, the shape #465 reported, kept as the default by ruling (BC-04: the
  studio sends `creator` whenever the cursor is not a creator). The `scope` token renders on the
  wire for all three arms (`cursor` | `creator` | `request_changes`).
- **Campaigns gain `denial_gate: hold | auto_reject` — an unattended campaign no longer parks forever
  at the engine's escalation gate (DES-L1 PR-1D; core #484).** `CampaignDef` gains the additive
  `denial_gate` (absent ⇒ `hold`, today). Under `auto_reject`, when a node's run pauses,
  `on_node_awaiting` reads the run's DURABLE open gate row (`interaction_requests.gate_kind`) — never
  the prompt's wording — and answers an `escalation` gate (a denied unit) with Reject through the same
  `actor::confirm_gate` arm an operator's Reject takes (D-2: cancel): `campaignNodeAwaitingHuman` is
  disclosed first, the run cancels, the node reconciles to `Cancelled` and its dependents follow the
  `OnSuccess` edge rule. "Escalation" is EVERY `escalate_denied_unit` class — a verdict, floor or
  boundary denial AND the dead-seat gate (a quota-exhausted seat cancels the node under `auto_reject`
  instead of waiting for a reassign). Def-, run-level and deliver gates HOLD under both policies — a
  gate the def or the launch asked for is never answered for the operator. Campaign NODES only: a
  single run (crew's interactive chat/draft/demo/edit subscribers included) still parks as today.
  Real-engine test: `auto_reject` cancels
  the escalation-gated node and holds the `human_confirm: all` node; `hold` parks both. core-ts
  `launchCampaign` doc lists the field (snake_case wire).

- **Linux floor: bwrap masks only the secret dirs that EXIST (core #460 / #493 / #415, F-SMOKE-001;
  DES-L2 §5).** The checks-sandbox argv pushed `--tmpfs <HOME>/<dir>` for every one of the six curated
  secret dirs with no existence check; bwrap `mkdir`s a missing `--tmpfs` destination and, under
  `--ro-bind / /`, dies BEFORE exec — `bwrap: Can't mkdir <HOME>/.aws: Read-only file system`, exit 1.
  Every repo-checks floor and every pinned validator on a Linux daemon whose `HOME` lacked one of the
  six therefore failed and blamed the work (`install` "failed"; `pinned validator failed: <criterion>`).
  The loop now takes `filter(is_dir)` — a missing dir has nothing to mask and its parent is read-only
  inside the jail, so nothing widens. A Linux regression test (`HOME` lacking the dirs → the wrapper
  runs `/bin/true`) rides the CI ubuntu leg, which now installs bubblewrap so the `#[cfg(unix)]`
  sandbox tests arm the real jail instead of printing their skip.
- **A launcher that fails to arm is never the check's failure (core #493, #460).** ONE predicate
  (`validator::launcher_failure`: an armed wrapper + a first stderr line of `bwrap:` / `sandbox-exec:`
  on a non-zero exit) at both floor spawn sites: the repo-checks floor records the check as
  `could_not_run` with `spawnError: "the OS sandbox launcher exited before the check ran: …"`, and the deterministic
  validator reports `Unrunnable` (rendered `pinned validator COULD NOT BE RUN … the OS sandbox launcher
  exited before the check ran: …`). Both still deny (fail-closed); the attribution is now honest. The validator's
  stderr is teed for the classification — it reaches the daemon log exactly as before.
- **The checks' `TMPDIR` leaves the worktree (core #489, F-RC1-132 / F-RC2-009b; DES-L2 §5 2A).**
  The floor set `TMPDIR` to `<worktree>/tmp/wicked-checks/tmp`; on a deep worktree (the RC1 rig's
  was 136 bytes) any test binding a Unix socket under it overflowed `sun_path` (104 bytes on macOS)
  and failed with `listen EINVAL` on every retry — 35 failures in wicked-bus's suite the code did
  not have. `TMPDIR`/`TMP`/`TEMP` now point at `<system temp>/wc-<6 random hex>` (mode 0700, drawn
  per floor, an existing path at the drawn name refused for a fresh draw, reaped with the floor),
  armed as the boundary's second write root — `run_floor` now prepares the scratch, THEN probes the
  sandbox with both roots. The env record's `tmpdir` changes accordingly (58 bytes on a macOS
  per-user temp dir). The worktree scratch keeps every other leaf.
- **Head and base cargo runs no longer share one `CARGO_TARGET_DIR` (core #480; DES-L2 §5 2B).**
  `cargo-target/head` vs `cargo-target/base`: cargo's mtime freshness check could hand a head check
  the base's test binaries through the shared dir (the contamination behind the benchmark's false
  regression, F-BM-009).
- **Windows names its gap (core #416).** With no OS write boundary the sandbox probe's reason on
  Windows now reads `Windows has no OS write boundary the engine can arm — no sandbox-exec/bwrap
  equivalent; the repository-checks floor never runs on this OS and a code-verifying phase fails
  closed at its gate; run the daemon on macOS/Linux or verify in CI` instead of the (true, silent)
  `no OS-sandbox tool on PATH`.
- **`.wicked/checks.json` `e2e` (core #482 item 3 / F-3R2-023; DES-L2 §5 2D).** An end-to-end
  suite the floor runs at the VERIFY stage only, after `test`/`test_targeted` — never at the
  creator floor; the deliver re-verify is a verify-stage floor and runs it too (BC-12 / BC-07). Nothing is auto-detected (absent or `false` ⇒ no `e2e` check); `timeout_s` and
  the baseline diff apply, and a run base that lacks the key fails the diff CLOSED ("the run base
  declares no `e2e` check (the change introduced it)"). The key set is now `typecheck · lint ·
  test · test_targeted · e2e · full · baseline_diff · timeout_s`; unknown keys are still refused.
- **Deliver honours the baseline diff (core #489 / F-RC1-132 / P7; DES-L2 §5 2E, D-22).** The
  deliver re-verify ran the floor with no base (`run_forcing_install` → `FloorContext::default()`),
  so ANY red check denied the deliver — including 35 failures the tip shared and qe verify had
  just passed. Deliver now calls the ONE floor entry `run_floor` with a real context: stage
  `verify`, the install forced on lockfile drift as before, base = the tip the work was lifted onto
  (else the run's base commit, now carried on `LiftContext`), the PINNED git dir. A failure the
  base shares is classified and does not deny; a head-only failure is a `regression` and does. With
  a base known the floor prefers the repo's `test_targeted` (unless `full: true`) and runs `e2e`,
  like verify. `run_forcing_install` is deleted (its only caller). No base at all ⇒ any red check
  denies, as before.
- **The repo-checks floor heartbeats on the unit's transcript stream (crew #581, F-BM-010).**
  After the worker returned, the floor (`typecheck`/`lint`/`test`, up to 3600 s per check) ran on
  the same thread with only `eprintln!` — the unit's live-output stream went silent for its whole
  duration, and crew's stall watchdog read run 8's 25-min `test` as a wedged worker and
  re-dispatched a second creator into the same worktree. `run_floor` is now wrapped in
  `with_floor_heartbeat`: the EXISTING `emit_delta` sink (→ `unitOutputDelta`) carries
  `repo checks floor (creator|verify): running the repository's own checks — N min` at the start
  and every 5 min until the floor returns. No new frame, hook, setting or `FloorContext` change;
  per-check durations stay on `repoChecksEvaluated.checks[].durationMs`. Disclosed: a
  `workerStallMinutes` below 5 would still read a live floor as stalled (default 15).
- **Cancel run KILLS a live Tool executor child (core#500, F-BM-008 — a cancelled run opened a PR
  2.5 h later).** The tool carrier had no lifecycle: `dispatch_unit` gave a tool unit `launch_seq
  0` (the "no launch" sentinel) and `run_tool_cmd` blocked on `Command::output`, so `CancelRun`,
  `ReassignUnit` and shutdown — which invalidate every other carrier's launch identity — reached
  nothing, and run 6's deliver script committed, pushed and opened a PR hours after `runCancelled`.
  A tool unit now takes the run's launch identity (`begin_launch(.., false)`, no epoch), the child
  runs in its own process group and is polled every 50 ms with the wrapped carrier's own
  `has_exited_unreaped` / `kill_child_tree` / `reap_bounded` loop; an invalidated identity kills
  the group (SIGKILL; Windows: the leader only), posts `StepStatus::Cancelled` with a `[killed:
  <reason>]` transcript tail (discarded by the existing stale guards) and ONE additive frame
  `toolExecutorKilled{session, ord, attempt, pid, reason, ranMs}` after `runCancelled` (or after
  `unitReassigned` → `toolExecutorDispatched` on a supersede). `reason` is the signal the child
  observed and may read `superseded` on an operator cancel — consumers key on order. Shutdown kills
  best-effort with no frame. Natural exits are byte-identical. Disclosed: SIGKILL skips the deliver
  script's `trap … EXIT` (one temp dir leaks per killed deliver); a cancel between `git push` and
  `gh pr create` leaves `wicked/<run>` on the remote with no PR; on Windows only the leader dies —
  a `gh pr create` already running completes; on a NATURAL exit the leader's group is quiesced
  (anything the script backgrounded and left running is killed with the phase, as for seats).
- **A free-text problem plans exactly ONE unit, the brief verbatim (D-11; core#393, crew #471 /
  #473, F-090).** `plan_units` split the operator's prose on newlines, sentence terminators
  (`.`/`!`/`?`) and semicolons and minted one unit — one council — per piece, so a three-paragraph
  recon brief became 11 councils per repo and the sentence "launch nothing until approved" ran as its
  own `build` unit. `split_problem` is deleted: the trimmed problem is the single unit's description
  (newlines kept — the live carriers pass the prompt as an argv element / JSON string and carry no
  line limit). Def-driven plans (`plan_from_def`) are unchanged.
- **A run whose EVERY seat is benched at distribution parks at a `dead_seat` escalation gate
  instead of dying in ~2 s (D-10; core#473-M1 = F-RC2-007, core#466, core#379, R5b).** The two
  all-benched `bail!`s in `distribute` (launcher bench on a re-plan; every seat benched on its own
  council ballots) now return the SAME typed `NoEligibleSeat` the intake raises (+ `benched_seats`
  as data; `Display` byte-identical — crew's intake parser still matches); `Command::PlanFailed`
  carries `anyhow::Error`; the arm downcasts and — instead of `sessionFailed` — persists the bench,
  seats every still-undistributed agent unit provisionally on the roster's first seat, writes the
  `dead_seat` denial on the cursor (still `Pending`, attempt unchanged) and takes the one denial
  route (`gateEscalated{condition: dead_seat}` → `awaitingHuman{gateKind: escalation}`): Reject
  cancels, Approve retries on that seat (a still-dead seat re-gates one unit at a time),
  `/reassign {cli}` names another, `{cli:null}` re-councils over a CLEARED bench (was the run's
  bench — a no-op after a sign-in). The skills-constraint refusal still fails the run. The ballot
  ledger gains one arm: an UNCLASSIFIED persistent failure (non-zero exit on every ballot, no vote)
  benches the seat at the threshold — crew's cross-run council-count ledger is deleted in its wave-3
  release. `councilSeatFailed.stderr/stdout/detail` and the dead-seat gate's `verdictSummary` are
  redacted (`redact_paths`: home, worker home, temp roots, other users' homes → tokens; classified
  on the raw text first; cap 4096 kept, not #466's 400 B). A `clis.toml` override that omits
  `[cli.acp]` over a built-in that carries one now warns on stderr (the seat runs wrapped and
  ungoverned; the wholesale-replace rule is unchanged).
- **The opencode seat's harness config denies the `task` tool; a tool call the seat itself refused
  is recorded in the unit transcript (F-W1-002; FIX-IT-ALL L4; BC-75 — proposed, user decision
  owed).** opencode 1.17.18's ACP layer forwards a `permission.asked` only for sessions it opened
  itself (`acp/permission.ts` `process()` → `tryGet(sessionID)` → return when absent; the session
  store holds only `session/new|load|resume|fork`): a `task` (explore) subagent's asks — six
  `external_directory` reads in the wave-1 P6 chat — never reached wicked-core and were never
  rejected either, so the seat sat on a 600 s dead turn until the budget killed it (upstream
  anomalyco/opencode#48232; fix PRs #48326 / #37902 open). One token in the one mechanism that
  already governs the seat: `OPENCODE_CONFIG_CONTENT` `permission` gains `"task":"deny"`
  (`wicked-council` registry) — the subagent is never spawned under ACP; the root session's own
  asks are answered exactly as before. And so the refusal is visible: `handle_update` records
  **any** `tool_call` / `tool_call_update` that ends `status: failed` — on every ACP seat, a seat's
  own refusal or a failed read / shell command alike — as `[tool call failed] <title>: <the seat's
  text>` in the unit transcript (bounded like a chunk; `locations` still collected from the update
  frame only), so the governance token scan over the transcript now also sees tool-error text; the
  text is appended unredacted — transcript redaction is the run-wide policy, not this change.
  Behaviour change register: **BC-75** (proposed — user decision owed: a seat-visible tool denial,
  and every failed tool call now in the transcript).
- **core-ts 0.7.29** — 2026-09-15 — npm release carrying the two engine changes since 0.7.28, #533
  (BC-79) and #532 (codex OAuth default), on main tip ce74cb7 (plus #531, the 0.7.28
  platform-lockfile re-stamp). **Behaviour changes:** **BC-79** — governed workers now receive
  `WICKED_RUN_PROJECT` in their environment (stamped only for a governed, proposal-submitting unit
  that carries a project), so estate proposals emitted during a run scope to the run's project
  instead of the ambient default; additive and serde-default, and inert until the garden-side reader
  lands (a repo-only run and an ungoverned unit are byte-identical to before). **Codex seat** — the
  default sign-in suggestion for the codex seat is now browser OAuth (`codex login`) rather than the
  device-code flow (`codex login --device-auth`), which stays available manually for headless
  contexts; suggestion-string only, no change to how a seat runs. Wire shape: additive only;
  `index.d.ts` unchanged (zero drift).
- **core-ts 0.7.28** — 2026-09-15 — npm release carrying the one engine change since 0.7.27, #529
  (F-W1-012), on main tip 8632066 (plus #528, the 0.7.27 platform-lockfile re-stamp). **Behaviour
  change:** the engine now strips the internal handoff scaffold (Work State / Next Move / Relevant
  Files) from rendered chat replies on every reply-boundary path — including the whole-output /
  compaction fallback — so the scaffold never reaches a rendered chat reply. The strip is bounded
  and fence-aware (a fenced code block is left intact); the durable transcript and unit outputs are
  untouched. Wire shape: additive only; `index.d.ts` unchanged (zero drift).
- **core-ts 0.7.27** — 2026-09-14 — npm release carrying the fifteen engine changes since 0.7.26
  (FIX-IT-ALL wave 3: L1 #513/#517/#518/#520, L2 #505/#510/#514, L3 #508/#511/#512/#523, L9 #522,
  L5 #525, L4 #524, plus the #526 build hotfix), all on main tip 37633d8 (plus #519, the 0.7.26
  platform-lockfile re-stamp). **Behaviour changes, in one place:** **#513** (L1-1A) — the acceptance
  fold reads the evaluator's own `VERDICT:` line; a non-PASS verdict denies into the human gate
  instead of auto-passing. **#517** (L1-1B) — the human gate gains `request_changes` and `amendScope`
  arms; each unit's rework attempts mint from that unit's own history. **#518** (L1-1C) — amendment
  scoping is proven end to end; `unitReworkAmended.scope` is rendered. **#520** (L1-1D) —
  `denial_gate: hold | auto_reject` so an escalation gate can be answered instead of parking forever.
  **#505** (L2-1) — the repo-checks floor uses a short private `TMPDIR`, splits cargo targets, bwrap
  masks only existing secret dirs, and a launcher failure is never scored as the check's. **#510**
  (L2-3) — `.wicked/checks.json` `e2e` runs at the verify stage only, after the test set. **#514**
  (L2-4) — the deliver re-verify runs the baseline-diff floor against the lifted-onto tip (else the
  run base); `run_forcing_install` deleted. **#508** (L3-3C) — a free-text problem plans ONE unit
  with the brief verbatim; `split_problem` deleted. **#511** (L3-K) — Cancel run kills a live
  Tool-executor child (the tool carrier takes the launch identity). **#512** (L3-H) — the repo-checks
  floor heartbeats on the unit's live-output stream. **#523** (L3-3A) — every seat benched at
  distribution parks at the `dead_seat` gate, not `sessionFailed`; council paths redacted. **#522**
  (L9) — deliver refusals park at an escalation gate; an explicit run base for PR revision; a
  `bug.fix` sweep line. **#525** (L5) — the chat reply is the answer after the last tool call, not
  every assistant block concatenated. **#524** (L4, F-W1-002/BC-75) — the opencode seat denies the
  `task` tool, and a tool call the seat itself refused now reaches the transcript. **#526** — the
  #524 × #525 `"tool_call"` match-arm collision collapsed into one arm (`-D warnings` build hotfix;
  no behaviour change). Wire shape: additive only; `index.d.ts` unchanged (zero drift on
  `finalize-dts.mjs`, regenerated by the wave-3 PRs). **Coupling to note:** wicked-crew 0.7.36 pins
  `wicked-core-ts ^0.7.27`.
- **core-ts 0.7.26** — 2026-09-14 — npm release carrying the eleven engine changes since 0.7.25
  (FIX-IT-ALL wave 1: L4 ①–⑦, L5 1.8, L10-5/-8/-9), all on main tip cad267e (plus #491, the 0.7.25
  platform-lockfile re-stamp). **Behaviour changes, in one place:** **#506** (⑦) — **the
  CLI-registered estate MCP hand-off is DELETED on both carriers, units and chats**: `mcpServers`
  is always `[]`, `permissions.allow` is `[]`, no `--mcp-config` file, no argv flag; workers ground
  through garden's estate SHIM — the graph pin is `WICKED_ESTATE_DB` and read-only is
  `WICKED_ESTATE_READONLY=1` on every worker child. **Requires wicked-garden ≥ 12.37.0** (the shim +
  the verdict text). **#498** (④) — the estate fence holds the `wicked-garden run|python` launcher
  spellings to the same read-only + pinned-store rule, and **every Evaluator-role unit's prompt
  carries the engine-owned `EVALUATOR_VERDICT_CONVENTION` line** (the evaluator convention is ON;
  the acceptance fold that parses it is core-ts 0.7.27). **#495** (①) — the Bash write and estate
  scans see through one wrapper level. **#496** (③) — `WICKED_RUN_*` markers on both worker
  Commands. **#499** (⑤) — every seat with a published generation is handed the launcher
  (`SkillsDelivery::LauncherOnly`). **#501** (②) — Bash writes judged under a fenced posture (a
  ReadOnly seat's write is a deny), the notes root admitted on both carriers, `mkdir` a write target,
  the guard unstages after its restore. **#502** (⑥) — wrapped units see their prior context
  (`PRIOR_CONTEXT_PREAMBLE`, clipped), ASSUMPTION markers anchored, `unitDispatched.baseSkill.handed`
  (the role-keyed base skill directive stays intake-gated; unset = none). **#507** (1.8) — **chat
  seats are handed the skills a unit gets** (`admit_chat`; a seat with nothing deliverable is
  refused at open with a remedy), the turn budget is named (600 s, a hypothesis), typed `TimedOut`,
  `chatReply.usage`, the chat boundary reads the seat's store pin. **#494** (L10-5) — state-home
  registry: `chats` registered, `interactive` a crew-placed root. **#497** (L10-8) —
  `.wicked/checks.json` for the repo-checks floor. **#504** (L10-9) — each of the five platform
  packages carries the stripped `wicked-core` hook binary stamped `wickedCoreVersion` (= the ROOT
  crate's 0.4.0); the release workflow asserts both lockfiles pin the same `wicked-estate*`. Wire
  shape: additive only. **Coupling to note:** wicked-crew 0.7.35 pins `wicked-core-ts ^0.7.26`
  (crew mirrors: L4-⑧, L5-crew-1, the L10-9 locator half).
- **core-ts 0.7.25** — 2026-09-14 — npm release carrying the six engine changes since 0.7.24 (the
  hardening train, Tier 1), all on main tip ef6c0f9 (plus #458, the 0.7.24 platform-lockfile
  re-stamp). **Behaviour changes, in one place:** **#477** (core#464, S1) — **every denial pauses
  at the escalation gate instead of failing the run.** Whatever the gate fold denies a unit for —
  the worktree guard, a boundary deny, a deterministic floor, the output gate, the agent judge,
  the evaluator≠creator pass — the run parks `awaiting_human` (`gateKind: 'escalation'`,
  `gateEscalated.condition` names the denial class) where it used to end `failed`: Approve
  re-dispatches the same unit, Approve+steer amends it, Reject cancels (a dirty worktree is kept).
  Bound read-only units get an engine-owned notes root outside every worktree. **Campaign nodes
  park `AwaitingHuman` on a denial too** — an unattended campaign has no auto-decider for that
  gate yet (core#484, open; a campaign denial policy follows). **#476** (core#467, core#469,
  F-RC2-009, S4a) — **the creator owes the repo-checks floor**: the `fix` phase provisions,
  typechecks, lints and tests in its own worktree and a red floor denies there, before the
  evaluator; a floor that exceeds its bound is classified `timed_out` (denial source
  `repo_checks_timeout`), never a failure; **baseline-diff** runs the same check on the run base,
  so a base-shared failure never denies — only a regression does. `repoChecksEvaluated` gains
  `outcome`, `floor`, `claim`, `env` and per-check `classification` / `preExisting` /
  `regressions` / `base` (additive). **#473** (core#461, S5) — a dead-class ballot corroborated
  by the dispatcher's own abstention **benches the seat for the run**; a worker exiting on a
  dead-seat refusal skips the triage judge and takes the failover ladder (bench → next eligible
  seat → the `dead_seat` escalation gate, never `sessionFailed`); the evaluator≠creator fallback
  is **disclosed** as `unitDistributed.distinctnessFallback: 'creator_seat' | null`; a roster
  with **no eligible seat is refused synchronously at intake** with the typed `NoEligibleSeat`
  error. **#472** (core#411, S6) — **state-home preflight + intake refusal**: `preflightStateHome`
  surveys the state home at boot and `launch_run` refuses an unregistered entry at intake with
  the remedy, instead of a first-worker fence failure; env-placed subtrees are registered.
  **#471** (#463 items 1+2, F-RC1-046/047, S8) — **estate shim allowlist**: read-only
  `wicked-estate` CLI subcommands and the `--readonly` + store-pinned estate shim /
  `wicked-estate-mcp` are ALLOWED in governed units, writes and unknown verbs stay denied
  fail-closed, every estate deny names the tool and the command with a remedy (advisory on fenced
  units, fatal on code-executing ones). **Requires wicked-garden ≥ 12.36.0**: the shim rule
  admits only a backend argv that spells `--readonly` with a pinned store (garden #1130, shipped
  by #1134 in 12.36.0) — an older garden's shim invocations are still denied. **#478** (core#468,
  S7) — **role-keyed BASE skill directive** on every agent unit (`WorkflowDef.base_skill_ref` /
  `WICKED_BASE_SKILL_REF`, intake-gated, existence-only seating, disclosed as
  `unitDispatched.baseSkill: {name, role} | null`) — **default OFF**: unset means no base
  directive; crew ships it warn-first. Wire shape: additive only. **Coupling to note:**
  wicked-crew 0.7.34 pins `wicked-core-ts ^0.7.25`; its mirrors are crew #558
  (`distinctnessFallback` + the 409 intake refusal), #567 (gate-on-denial tests), #557 (base
  skill default + disclosure) and #555 (state-home boot warning).
- **core-ts 0.7.24** — npm release carrying the one engine change since 0.7.23, on main tip
  11d3b66 (plus #455, the 0.7.23 platform-lockfile re-stamp): **#456** (acceptance findings
  F-E2E-030 / F-E2E-029 / F-E2E-028). **The deliver phase is always human-gated.** The engine
  pauses before the `deliver` Tool unit — the one step that leaves the machine — whatever the
  run's `human_confirm` policy says, and the prompt names the branch, the repo and the gh account
  that will push. The only opt-out is the launch setting `autoDeliver` (core-ts
  `LaunchOptions.autoDeliver?: boolean`, absent ⇒ gated; `LaunchSpec.auto_deliver` on the engine;
  `human_confirm: none` is NOT an opt-out) (F-E2E-030). **The repo-checks floor provisions the
  declared dependencies INTO the run worktree** with a frozen lockfile (`--ignore-scripts`,
  isolated cache) before running checks — a hollow or partial `node_modules/` (any declared
  dependency without `node_modules/<name>/package.json`) triggers the install and the check names
  the first missing dependency; a failed install is reported as an environment finding
  ("dependency provisioning failed — … not a verdict on the change") with the install's own
  output, never a bare ENOENT denial (F-E2E-029a). **Best-effort install fence:** a mutating
  `npm`/`pnpm`/`yarn`/`bun` invocation whose effective directory escapes the unit's worktree is
  refused — following `cd`/`pushd`/`popd`, `--prefix`/`-C`/`--dir`/`--cwd`, `env -C`,
  `npm_config_prefix=` and global installs — stateful across tool calls per `(run, unit,
  attempt)` on both carriers (the ACP permission bridge and the hook), advisory per tool call,
  disclosed as `workerToolCallDenied` with the `install fence:` reason prefix. It is never
  claimed hermetic: each distributed agent unit now also emits an additive `sandboxPosture
  {session, ord, cli, posture: 'os' | 'advisory', reason}` naming the seat's write containment,
  and F-E2E-029b stays OPEN until OS containment (`os_sandbox: true`) is armed for the seat.
  **Cancel keeps a worktree that holds uncommitted work** (a clean one is still reaped) and emits
  `worktreeRetained {session, path, reason}`; kept worktrees ride the
  `WICKED_COMPLETED_WORKTREE_KEEP_DAYS` window (F-E2E-028). **`awaitingHuman.gateKind`**
  (`run_level` | `def` | `deliver` | `terminal` | `escalation` | `failure` | `triage`; `gate_kind`
  on the durable interaction request) — consumers key on it, never on the prompt text. Wire shape,
  additive only: `autoDeliver` optional on `LaunchOptions`; `auto_deliver` on the run DTO
  (`#[serde(default)]`, always present on a new engine — a consumer promises a gate only when it
  is present); new `gateKind`, `sandboxPosture`, `worktreeRetained`. **Coupling to note:**
  wicked-crew 0.7.33 pins `wicked-core-ts ^0.7.24` and reports `/health.capabilities.deliverGate`
  true on it.
- **core-ts 0.7.23** — npm release carrying the two engine fixes since 0.7.22, all on main tip
  f37e325 (plus #451, the 0.7.22 platform-lockfile re-stamp): **#452** (acceptance finding
  F-7R3-001) — routing benches a seat that is DEAD for the run, not only one that is signed out.
  A seat whose council ballots all fail with a quota / rate-limit / billing-class refusal, a seat
  whose binary is not installed, or one that times out for the dispatcher's whole
  consecutive-failure streak (`WICKED_COUNCIL_SEAT_BENCH_THRESHOLD`, default 2) with no vote in
  between is benched for the run, and `unitDistributed.degradedReason` names the seat and the
  kind (`1 of 5 seats benched: copilot (quota_exhausted (3/3 ballots) — ballot)`). The quota
  verdict is a refusal-frame classifier over the seat's own words — a self-framed provider
  sentence or API code anywhere in the judged output, or a whole-word quota term beside refusal
  phrasing on one of the last six lines and only under a non-zero exit; never an identifier such
  as `rate_limiter`, never a bare `429`/`402` — and not-installed is judged from the spawn error
  kind, never from text. Deny-dominates both ways: one successful ballot keeps the seat, an
  unclassified failure proves nothing. The worker and judge transcripts classify with the same
  frame and bench by the same rule (`quota_exhausted` only while the seat has no successful unit
  in the run). **`BenchedSeat.reason` is free text and heterogeneous by design** — the bare
  `not_logged_in` token, `quota_exhausted (k/n ballots)`, `not_installed (k/n ballots)`,
  `timed_out (k/n ballots, no vote returned)`, or the launcher's own words — consumers render it,
  never parse it. **`UnitEvidence.judge_refusals`** `[{seat, reason}]` (additive,
  `#[serde(default)]`) carries the judge's refusals with their cause beside the unchanged
  `judge_auth_refusals`. **#453** (acceptance finding F-E2E-011) — a plan whose every unit is a
  Tool executor needs no CLI seat: crew hands its tool-only `onboarding` workflow `clis: []` by
  design, and 0.7.22 refused it ("no eligible seat … every configured seat is benched") about one
  second after launch, so no registered repo got a graph. The seat requirement is now per UNIT —
  a tool-only plan is routed `tool` before any eligibility verdict, and the empty-eligible refusal
  fires only when at least one planned unit actually needs a seat (a tool unit beside an agent
  unit on an empty or all-benched roster is refused exactly as before). Wire shape, additive
  only: new `councilSeatFailed.reason` tokens `quota_exhausted` / `not_installed`, new free text
  on `degradedReason`, one defaulted field on `UnitEvidence`; `unitDistributed` for tool units
  reads exactly as before. **Coupling to note:** wicked-crew 0.7.32 pins `wicked-core-ts
  ^0.7.23`.
- **core-ts 0.7.22** — npm release carrying the two engine changes since 0.7.21, all on main tip
  18f1dab (plus #446, the 0.7.21 platform-lockfile re-stamp): **#448** — `scripts/finalize-dts.mjs`
  parses again (the four unescaped backticks #444 left in its doc template broke `npm run build`
  from source; the published 0.7.21 `index.d.ts` was intact) and CI now `node --check`s the
  finalizer and reproduces the committed `index.d.ts` from it. **#449** (wave 6 — the governed
  testing journey, acceptance findings F-7R2-005/006/012/013/019): the worker remote-write fence
  (claude Bash deny rules, a segment-wise command filter on both carriers, and a credential/ssh
  strip on every seat spawn) — exactly what layer 3 guarantees: a `git` running with the seat's
  environment intact cannot push anywhere — https, `ssh://`, `git@host:`, `user@host:`, `host:`,
  `git://`, `file://`, a path — whether the remote is spelled on its command line, in the
  repository's config or through an operator `pushInsteadOf`, and cannot read a credential helper;
  health-aware routing that benches signed-out / auth-failed seats for the run; the default
  repo-checks floor + a judge distinct from the creator for prose-planned units, or an honest
  UNGATED verdict; ACP auth fallback kinds with no wrapped retry; the run branch recorded and a
  completed run's worktree retained. Wire shape, additive only: **`workerToolCallDenied`**
  {session, ord, attempt, cli, carrier, role, tool, command, reason, remedy} (new event; a refusal
  is advisory — one tool call, not the unit); **`gateEvaluated.ungated`** + **`ungatedReason`**,
  **`floorNote`** (why the deterministic layer is absent) and **`judgeSkippedReason`** (why no
  judge was convened); **`repoChecksEvaluated.sandboxLevel`**, **`sandboxError`**, **`detectError`**;
  **`unitDistributed.degradedReason`** set on EVERY routing arm whenever eligible < configured
  (the Council arm used to emit `null` unconditionally); **`councilConvened.clis`** names only the
  eligible (unbenched) seats; **`acpFallback.fallbackKind`** gains `auth_failed` and
  `unauthenticated`; **`runBaseResolved.runBranch`**; `AgentSession` gains `run_branch`,
  `base_commit`, `finished_at` and `benched_seats [{cli, reason, source}]`; and on the INPUT side
  `AgenticCli.health: {usable, reason} | null` (serde-default) carries the launcher's sign-in
  verdict. Consumers: render `gateEvaluated.ungated: true` as UNGATED with its reason, and a
  `repoChecksEvaluated` with `checks: []` as "0 checks detected", never "checks passed".
  **Coupling to note:** wicked-crew 0.7.31 pins `wicked-core-ts ^0.7.22` with
  `wicked-crew-api-types` 0.36.0.
- **core-ts 0.7.21** — npm release carrying the three engine changes since 0.7.20, all on main tip
  d5b12bb: **#442** (core#441, acceptance finding F-079) — every seat that receives a skills
  delivery (pi, copilot, opencode, claude; both carriers) is also handed `WICKED_GARDEN_ROOT=<pinned
  snapshot root>` and `<root>/scripts` at the front of `PATH`, derived from the same generation as
  the skills, so the `wicked-garden` launcher resolves the snapshot's synced `.venv`; over ACP the
  skills lever is judged from the SEAT binary, so pi behind `pi-acp` is judged as pi and handed the
  deliverable portable skill directories as `WICKED_PI_SKILL_DIRS` (the variable being SET is the
  delivery, an EMPTY value means `--no-skills` alone, UNSET means no delivery), with
  `skillsSnapshotHanded {path: "acp", cli: <seat key>}` emitted once per spawn. **#443** (core#441,
  F-079) — the codex skills lever: the engine-minted `CODEX_HOME/skills` is populated from the
  pinned snapshot (flat by frontmatter name, copies, serialized by an exclusive OS file lock, a
  per-generation `.wicked-skills-gen` marker so an unchanged generation is a no-op and a new one
  replaces exactly what the previous generation wrote), before the seat spawns and before
  `skillsSnapshotHanded {cli: codex}` is emitted, on both carriers. **#444** (acceptance finding
  F-4R2-004) — the creator write posture is derived per unit from its ROLE (`WritePosture::of`):
  `executes_code: false` + evaluator ⇒ read-only (unchanged), + creator + BOUND ⇒ deliverable-roots
  (writes allowed inside the launch-validated `extra_write_roots`, refused into the tree under
  review), + creator + UNBOUND ⇒ no fence; `evaluatorToolCallDenied` gains the additive `role`
  (`creator` | `evaluator` | `neutral`) and `posture` (`read-only` | `deliverable-roots`) fields,
  and the gate hook (`WICKED_DELIVERABLE_ROOTS`) and the ACP fence judge ONE identical
  deliverable-root set. Wire shape: additive only. **Coupling to note:** wicked-crew 0.7.30 pins
  `wicked-core-ts ^0.7.21`, `wicked-crew-api-types` 0.35.0 and `agent-acp-bridges` 1.1.1 (the
  crew-side `pi-acp` bridge that turns `WICKED_PI_SKILL_DIRS` into `--no-skills --skill …`).
- **core-ts 0.7.20** — npm release carrying the one engine change since 0.7.19, #433 (core#431 — the
  Phase 3 acceptance re-run findings F-3R2-013 / -010 / -007 / -009): deliver lifts onto the current
  base — a freshly minted worktree is based on the fetched remote default tip when the clone's
  `HEAD` is strictly behind it (`runBaseResolved`), and the `deliver` unit lifts in memory (`git
  merge-tree`) then re-verifies whenever the tree is not the verified tree (`deliverLiftEvaluated
  {outcome: unchanged | lifted | conflict | skipped | failed}`; a manifest/lockfile move forces the
  install step; both fetches are non-interactive); the engine restores the creator's tree on an
  evaluator mutation and keeps the discarded edits reachable as a suggestion ref (`worktreeRestored
  {discarded, suggestionRef}`); `gateEvaluated` names the judge (`judgeCli` / `judgeDistinct`);
  read-only ACP evaluators — an admitted ACP seat's write-class tool call is refused under
  `executes_code: false` (`evaluatorToolCallDenied`) and an unadmitted or unproven
  (`governance_verified == false`) seat is rerouted to the wrapped carrier (`acpFallback
  {fallbackKind: "read_only_requires_wrapped"}`); and the run-branch precondition — `HEAD` must be
  attached to `refs/heads/wicked/<run>` before anything is lifted, reset or cleared. The four new
  events are pinned in `index.d.ts` / `CoreEventJson`. **Coupling to note:** `wicked-crew-api-types`
  0.33.0 and wicked-crew 0.7.30 consume the new events; crew 0.7.29 stays on `wicked-core-ts
  ^0.7.19`.
- **core-ts 0.7.19** — npm release carrying the engine changes since 0.7.18: event `seq` stays
  monotonic per run across daemon restarts — the first record an engine writes for a run raises the
  counter past the run's persisted max, and that record carries `daemonRestarted: true` (#420,
  core#408); dead-letter spool records carry `ts` / `pid` / `origin` (`WICKED_APPS_EMIT_ORIGIN`) and
  the emit seam gains the `eventStoreCount` + `replayEmitOutbox` statics (#421, wicked-crew#495
  companion), hardened by #429 (core#428 — greedy userinfo redaction, a legacy record's
  `deadletter_reason` / `spooled_by` redacted before they become store metadata, the unstamped-line
  conflation note); repo graphs live under the daemon state home and an in-tree `.codegraph` is
  never adopted (#425, core#406), with the boot migration hardened — no-replace install, a relative
  `WICKED_ESTATE_REPO_GRAPH_ROOT` rejected, a 300 s overall budget (#430); per-seat configuration
  roots for EVERY CLI, a seat's startup banner never reaching the answer (#426, core#410), and the
  chat-scope validator refusing dot segments and non-directory read roots with admission on an armed
  floor (#435, #410 hardening); worker deny rules are the ones the CLI enforces — `Edit(path)`, no
  inert `Write(path)` twin (#434, wicked-crew#524) with every inert path-rule form (`MultiEdit` /
  `NotebookEdit` / `Glob`) lifted to its enforced twin and the `bypassPermissions` sentence
  re-measured (#436); and the napi-release workflow now re-stamps main's lockfile itself after a
  publish (#427 — #423 was the last manual re-stamp, for 0.7.18). **Not in this release:** #433
  (deliver lifts onto the current base and re-verifies after a lift; the creator tree is restored on
  evaluator mutation; the judge is named; read-only ACP evaluators) was still open when this train
  left — it ships in core-ts 0.7.20 immediately after. **Coupling to note:** wicked-crew 0.7.29 pins
  `wicked-core-ts ^0.7.19` (its `it.runIf(replayEmitOutboxSupported())` governance branch runs, not
  skips, on this binding); `wicked-crew-api-types` 0.32.0 is already published, and 0.33.0 follows
  with #433's wire.
- **core-ts 0.7.18** — npm release carrying the two engine changes since 0.7.17: council ballots
  run on the seat's worker home, not the daemon's `CLAUDE_CONFIG_DIR` (#413, F-030 / F-031 / F-013
  — ONE carrier-aware, fail-closed resolver in `wicked_apps_core::spawn` shared by the ACP worker
  spawn, the wrapped worker and the ballot spawn; `councilSeatFailed` gains ADDITIVE `stdout` +
  `reason` (`not_logged_in`); the roster's claude `login_invocation` — `registryRoster()` — is the
  RESOLVED absolute worker dir, and no command at all when it cannot be resolved); and evaluator
  phases cannot mutate the worktree while `verify` runs the repo's own checks as a deterministic
  floor (#414, F-036 / F-039 — the worktree guard denying ANY change under an `executes_code:
  false` phase with the new `evaluatorMutatedWorktree` event, the read-only no-code posture on
  non-claude seats (codex `--sandbox read-only`, pi `--exclude-tools edit,write`, a write-capable
  lever-less seat refused before launch), registration refusing a code phase whose gate evaluates
  nothing (`WorkflowDefError::GateEvaluatesNothing` / `UnverifiedEvidence`), and the sandboxed
  `repo_checks` floor with the new `repoChecksEvaluated` event; `UnitEvidence {worktree_guard,
  repo_checks}` rides `ApplyStepResult` and the bus `task.completed` payload, serde-default). Both
  #414 events are pinned in `index.d.ts` / `CoreEventJson`. **Coupling to note:** a wicked-crew
  whose mirrored defs lack the #414 gate pins is refused at registration by this engine — deploy
  alongside the crew release that carries them (wicked-crew#507). Also carries the
  `start_acp_process_with_write_roots` doc fix parked from #413 ("Nine parameters" → ten).
- **core-ts 0.7.17** — npm release carrying the three engine changes since 0.7.16: the skills
  snapshot engine (#399 — one skills input, `WICKED_SKILLS_SNAPSHOT`, handed to both carriers —
  ACP `plugins` handshake bound to the cached session / wrapped `--plugin-dir` — joined to the
  READ roots, the explicit state-home Read fence with its static registry, and the degradation
  ladder); seat routing honours skill portability (#402 — candidate seats narrowed before the
  council votes, `NoEligibleSeat` refused at plan time, `UnitDistributed` gains the additive typed
  `seatConstraint` mirrored as `UnitDistributedEventJson` in `index.d.ts`); and the evals lane's
  operator-authored `effect` + `EvalReport.rule_coverage` (#398, additive wire shape). Dependency
  note: the engine now pulls `serde_yaml` 0.9.34 (deprecated upstream; the `+deprecated` lockfile
  pin) for the skills-manifest parse — a known, accepted residual until the parser migrates.
- **core-ts 0.7.16** — run-provenance env: wicked-core stamps `WICKED_RUN_ID`, `WICKED_RUN_UNIT`, and `WICKED_RUN_AGENT` into the worker's estate-mcp launch env (both carriers) so proposal.submit (DES-MEM-FACETED-001) attributes proposals to the run/unit/agent.
- **core-ts 0.7.15** — npm release carrying DES-GROUNDING-001 + gov-008 Boundary 1: governed workers
  now ground in the wicked-estate index — the estate MCP is loaded via `--mcp-config` (not the inert
  `--settings` `mcpServers` key) and allow-listed (`permissions.allow`), run `--readonly` so the tool
  surface is read-only (#383); the OS-sandbox write-deny floor is generalized from validator scripts
  to wrap the CLI worker spawn (worktree = only writable root, default-OFF `os_sandbox`), disclosing
  a new `SandboxUnenforced` CoreEvent and continuing when it cannot arm (#384); and the worker Bash
  boundary fatally denies the `wicked-estate` CLI family (#385).
- **core-ts 0.7.14** — npm release carrying #377 (umbrella #360): opencode is the FIRST admitted
  non-claude ACP seat, input-governed via a harness-provisioned config (`OPENCODE_CONFIG_CONTENT`,
  no tracked-file mutation), re-proven against the provisioned config, version-pin guarded; the
  version-pin probe now mirrors the spawn's Windows `.cmd`-shim retry so npm-shim adapters are
  not spuriously downgraded on Windows.
- **core-ts 0.7.13** — npm release carrying #371 (issue #364, umbrella #360): ACP
  input-governance admission is an explicit, evidence-gated adapter capability
  (`acp_input_governance`, default false) instead of the `cli_runs_claude` name predicate.
  claude (the one proven adapter) stays admitted; an unadmitted ACP-configured seat is loudly
  disclosed on the audit wire (`GovernanceUnenforced`, scoped to seats that actually take the
  ACP path); an omitted capability on a user-TOML override inherits the builtin's value.
- **core-ts 0.7.12** — npm release carrying #361 (issue #358): `ReassignUnit` now kills an
  in-flight WRAPPED-fallback worker via an identity-keyed cancel registry (`run_id`, epoch,
  `launch_seq`) with a reassign tombstone covering the dispatch-to-registration race — the
  superseded zombie can no longer mutate the run worktree until the 2h ceiling. Reassign kills
  report `Cancelled` (never `TimedOut`); operator cancel and the turn ceiling are unchanged.
- **core-ts 0.7.11** — npm release carrying the perf-program engine changes since 0.7.10:
  the agy seat council-disabled by default (#354), the actor-scoped seat-health bench +
  abstention-aware quorum + one-wave dispatch (#355), `StepStatus::TimedOut` distinguishing
  the turn ceiling from an operator cancel (#357), and the idle-tick WAL checkpoint on the
  actor's own connections (#356 — needs `wicked-estate-{store,memory,knowledge}` ≥0.14.7, the
  backport line carrying `checkpoint_truncate`; `wicked-estate-core` stays on its 0.14.x pin).
- **Idle-tick WAL checkpoint on the actor's own connections (perf #5).** The actor loop's
  blocking `recv` became `recv_timeout(5s)`: a full tick of channel silence with
  `in_flight` empty and ≥60s since the last checkpoint (env knob
  `WICKED_CORE_WAL_CHECKPOINT_SECS`, `0` disables) TRUNCATE-checkpoints all three actor-owned
  WALs — graph store (`AnyStore::checkpoint_truncate`; the Postgres arm is a no-op),
  memory (`<estate>.mem`), and knowledge (`<estate>.knowledge`) — via
  `wicked-estate-store 0.14.7`'s busy-tolerant `checkpoint_truncate` (a concurrent
  `open_readonly` gate-hook holder defers it; it never blocks the writer). Fixes WALs
  outgrowing their DBs (core.db 3.35MB vs 4.19MB WAL). Requires the estate-store-family 0.14.7
  backport publish (pins bumped; 0.14.6 already exists on crates.io without the API).
- **core-ts 0.7.10** — npm release with the crew#427 engine fix since 0.7.9: the non-claude
  adversarial-review seat (codex) now runs BOUNDED on the governed-worker path
  (`--sandbox workspace-write`). Its declared sandbox posture is applied on that path — it was
  dropped before, so a codex evaluator ran under codex's default read-only sandbox and refused the
  temp/socket writes the verification suite needs — and the in-boundary `TMPDIR→<cwd>/tmp` scratch
  redirect now covers non-claude seats too. A code cap (`bound_ungated_posture`) keeps the RESOLVED
  posture bounded regardless of a stale/hand-edited `clis.toml`: any sandbox-disabling token
  (`--dangerously-bypass-approvals-and-sandbox`, `--sandbox danger-full-access`, `=`-attached, or a
  stray value) is rewritten to `--sandbox workspace-write`, so the boundary holds in code rather
  than depending on operators migrating a TOML. User-registry path resolution now goes through the
  shared `default_user_path` (HOME→USERPROFILE) on both the posture and invocation paths, so the
  override composes consistently on Windows.
- **core-ts 0.7.9** — npm release with two engine fixes since 0.7.8: a seat override that omits
  `trust_flags` now inherits the built-in's trust posture (crew#419 / #349 — a stale codex
  override no longer silently runs the seat in a read-only sandbox where governed work refuses),
  and ACP bridges spawn in their own process group so a terminal/group signal can't reach an idle
  bridge (crew#290 / #350, `#[cfg(unix)]`).
- **core-ts 0.7.8** — npm release cut with the due-diligence engine fixes since 0.7.7:
  campaign-safe worktree names + ownership-marked trees + a reaper that spares live campaign
  worktrees (crew#337 / #345, #347), and the single elicitation-capability predicate — a seat
  advertises exactly what its turns serve, stock claude and codex seats included
  (crew#341-adjacent / #346).
- **core-ts 0.7.7** — npm release cut with everything below since 0.7.6: the ACP dead-session
  liveness probe (crew#340 / #343), the creator evidence floor + `executes_code` plan-carry
  (crew#311 / #342), launch-declared `extraReadRoots` (#294 / #340), widened markdown steering
  ids (#335 / #338), replace-scope eval-corpus import (#336), and hermetic `cargo test`
  (#339 — the suite no longer writes the operator's real home).
- **Rejected units keep their transcripts + machine-readable deny** (usability review #1,
  core-ts 0.7.6). The `work_output` record is now written for EVERY gated unit: a denied/failed
  unit keeps whatever PARTIAL output existed at rejection, flagged `resolution: "rejected"`
  beside the structured denial; a unit denied BEFORE any output existed persists an explicit
  failure record (no output, denial only) — so the transcript read returns honest structure
  instead of nothing exactly when an operator is diagnosing a failed run. ADR-0003 unchanged:
  `get_work_output` (evaluator artifact-passing, context injection) filters rejected records and
  still returns approved output only. The actor's own rejection paths (worker failure, the
  triage judge's FAIL verdict, substance gate, deliverable floor, elicitation failure) persist
  the same flagged record with the unit's FULL partial output. NEW `UnitDenial` — the machine-readable twin of the `denial_reason` prose:
  `{source, reason, claim_id, rule_ids, denied_tool, phase}` — rides the persisted `WorkUnit`
  (additive `denial` field), `UnitOutcome`, `gateEvaluated` (camelCase `denial`, beside the
  retained `denialReason`), and `fold_input_denial`'s return (claim id + firing policy ids + the
  denied tool recovered from the decisions log's tool-call annotation). NEW read path
  `get_unit_transcript` / `Core::unit_transcript` / napi `unitTranscript(unitId)` →
  `{unit_id, resolution, partial, phase_status?, output?, denial_reason?, denial?}`. The existing
  `workOutput` binding keeps its `string | null` shape — a rejected unit now answers with its
  partial output (`null` only when none was ever stored), which released crew 0.7.3 serves and
  studio 0.4.3 renders unchanged.
- **STEERING unification — one steering-rule model** (STEERING program, gov-model lane). The
  wiki/rules model and the standalone governance `Policy` model MERGE into `ConformanceRule`:
  new optional/defaulted fields `steering_type` (enum-as-string over
  `architecture|development|security|testing|operations|compliance|design-ux`, default
  `architecture` — INV-S1), `applies_to` (inclusion, the exact `Policy.applies_to` SELECT
  semantics), `excludes` (the NEW exclusion twin — exclusion dominates), `weight` (finite ≥ 0,
  default 1.0 — recall orders severity → weight desc → id; stored gate-priority signal — INV-S2),
  and the merged enforcement half `effect`/`trigger`/`obligations`/`criteria` (a rule WITHOUT
  `effect` is recall-only exactly as before; `effect` + blank `applies_to` or a bad trigger regex
  is refused — INV-S3). Every field is skipped at its default, so pre-steering rows parse
  unchanged (the additive migration happens on read) and a rule that uses none of them keeps the
  2.x wire shape byte-for-byte. INV-C1 is now scoped to the reserved `PAT-`/`POL-` namespace;
  other ids (migrated policies keep theirs verbatim; UI/chat-authored rules mint their own) need
  only be non-blank. `register_policy` became a thin shim (dual-writes the effect-bearing
  steering rule + the legacy `Other(POLICY)` audit node; refuses an id collision with a
  recall-only rule); `retire_policy` retires both rows; `select_any`/`decide` read the UNIFIED
  store (legacy-only rows union in at read time so an un-migrated store never fails open), and a
  golden test proves a migrated policy's decisions are BYTE-equal to its old row's.
  `migrate_policies_to_steering` is the one-time idempotent migration (`rules ingest` runs it;
  kind→steering_type mapping documented in `steering.rs`: the seven types map to themselves,
  `guardrail`/`gate` and every other legacy kind → `operations`; ids unchanged, `retired`
  honored, legacy nodes retained for decision-audit resolvability). `RuleQuery` gains the
  `steering_type` facet (recall + estate `rules.recall` wire-compatible); NEW `list_rules` +
  `wicked-core rules list [--type <t>] [--include-retired]` is the management/audit listing
  (decide-lane rows always shown; retired rows listable — closes the recall-skips-retired
  listing gap); `rules recall` gains `--type`; the scoreboard gains a per-steering-type
  population breakdown (`by_type`); MarkdownAdapter frontmatter gains optional
  `steering_type`/`excludes`/`weight` keys and `applies_to` now rides onto minted rules;
  UI/chat provenance sources are first-class. `conformance-rules.schema.json` bumped additively
  to contract 1.1.0 (bundle 1.2.0): new optional properties, id pattern relaxed outside the
  reserved namespace, `metadata.schema_version` widened to `enum [1.0.0, 1.1.0]`.
- **Fan-out contract across the deliberate store split** (AW-5 / arch-R3, decision record
  `.product/DES-OUTGOV-008-fanout-placement.md`). `wicked-core rules fanout <dir>` fans ONE ruleset
  (the `rules ingest` layout) out to the three lanes a governed run reads — (a) the enforcement
  store the gate hook selects/recalls from, (b) every discovery graph the workers' estate MCP binds
  (native `NodeKind::Rule` copies; deny-path policies do NOT replicate here), (c) one knowledge
  rationale chunk per rule (id-keyed `rule-rationale/<ID>` upsert, `source` = the rule's
  `provenance.ref`, the PAT-/POL- id embedded in the chunk text) — and smoke-verifies every cli
  lane against a FRESH handle on the same `--db` a worker is handed, through the consumers' own
  read paths (`recall_rules`, policy round-trip, knowledge recall). The receipt is a manifest
  (v1.0) keyed on the stable PAT-/POL- ids mapping each rule to its three copies; any missing copy
  fails the WHOLE fan-out loud. A daemon-held store is NEVER CLI-written (single-writer invariant):
  `--enforcement-crew-api <url>` records the pending transport and emits the
  `POST /api/v1/governance/{policies,rules}` payload instead, and any lane path under
  `~/.wicked-crew` is refused before a single lane is written. Crate surface:
  `wicked_governance::{fanout, load_ruleset, FanoutManifest, FanoutScope, FanoutTargets, …}`.
- **`scope: workspace` in the fan-out manifest** (AW-6 / arch-R20 decision). Cross-repo doctrine
  placement decided: replicate-to-every-repo — a workspace-scoped fan-out carries one discovery
  copy per live repo graph (caller-enumerated; zero discovery targets refuse loudly), with id-keyed
  idempotent re-ingest keeping the N copies syncable. Zero engine change. Option (b), a
  workspace-root store with multi-`--db` resolution, is documented and parked as P-2 in
  DES-OUTGOV-008 — unparking requires an estate-owner ruling on resolution + gate precedence.
- **MarkdownAdapter on the `SourceAdapter` ingest seam** (AW-3 / arch-R1). One parse convention —
  YAML frontmatter (`id`, `title`, plus optional `status`/`enforcement_class`/`applies_to`/`scope`/
  `supersedes`/`domain`/`confidence`/`targets`) and a `## Rules` section of
  `- <PAT|POL-nnn> (<severity>): <statement>` items. All output materializes through the existing
  `normalize_bundle` fail-closed invariants (no second parse path); a malformed doc fails LOUD
  per-file with path + reason, never a silent skip; a doc without a Rules section is a valid
  doc-only ingest. `wicked-core rules ingest --dir <path>` now ingests frontmattered `*.md` docs
  anywhere under the directory alongside the existing `policies/*.json` + `rules/*.json` lanes,
  with cross-lane duplicate-id refusal.
- **Schema-document nodes** — `wicked_governance::register_schema_nodes` registers the 4 governance
  schemas on the graph (one node per schema file, keyed by `$id`, carrying contract + bundle
  version); `rules ingest` refreshes them on every successful run (the schemas/README.md AW-3 seam).
- **wicked-governance owns the 4 governance schemas** (AW-2 / arch-R10, #309). Re-homed byte-for-byte
  from the retired wicked-brain repo at bundle VERSION 1.1.0 (`crates/wicked-governance/schemas/`),
  embedded via `include_str!` with lift-fidelity + INV-C4 vocabulary guards; garden vendors from
  this copy. Also adds the thin root `CLAUDE.md` pointer stub (AW-1).

- **A chat reply is the ANSWER — the text after the turn's last tool call — not every assistant block concatenated (F-W1-004, wave-1 P6 gate; R-L5-2).** `exec_turn_acp_posture` appended every `agent_message_chunk` to `output`, so claude's Q1 `chatReply.text` opened with "Let me explore the key repos in parallel to trace this flow.Now let me read the core files in parallel.Now let me look at…" — the tool monologue the scope statement forbids, glued without separators before the answer (F-RC1-115 / F-069 narration class; the criterion-5 regex passes). Crew cannot separate the two: a `tool_call` start fell into `handle_update`'s `_ => {}` arm and left no mark in the frames it receives (only text deltas; no tool frames for chats). Now `handle_update` records `answer_from = output.len()` at every `tool_call` start (`TurnResult.answer_from`, additive), and `chat_turn` surfaces `TurnResult::chat_answer()` — the banner-stripped, trimmed text after the LAST tool call, or the whole output when nothing was said after it (loss-averse) or no tool was called (today's behaviour). The narration was already streamed as `chatDelta`s, where the studio narrates it; it never re-enters the reply or the at-rest transcript. UNIT outputs are untouched (`output` stays whole: prior-output injection and the evaluator verdict line read the full text). Tests: `a_tool_call_starts_the_answer_and_the_chat_reply_is_the_text_after_the_last_one`; the chat-seat scope test's stub now speaks narration → `tool_call` → answer and asserts the reply is the answer while the deltas carry both.

### Fixed
- **Repo-graph migration hardening (#406 follow-up).** The completed copy is installed with a
  NO-REPLACE `hard_link` + `remove_file` (a `rename` would silently replace on Unix): a graph that
  appears at `<key>/estate.db` while the copy runs — an indexer racing the boot — wins and the temp
  is discarded (`Install::LiveGraphWon`). A RELATIVE `WICKED_ESTATE_REPO_GRAPH_ROOT` is rejected
  (warned once) and the precedence falls through to the state home, so the write resolver can no
  longer mint `./<key>/estate.db` in the cwd while the sandbox classifier grants nothing. The boot
  has an OVERALL migration budget (300 s across all repos, on top of the 60 s per copy): once spent,
  the remaining legacy graphs are `Deferred` — reported, untouched, copied at the next boot — so an
  upgrade with many stale or locked graphs cannot keep the daemon unavailable for N × 60 s. The
  STEERING guide's `rules fanout` example names `<state-home>/repo-graphs/<repo-key>/estate.db`.
- **Worker deny rules are the ones the CLI enforces — no more inert `Write(<path>)` twins
  (wicked-crew#524, acceptance finding F-3R2-004).** `execute_wrapped::deny_rules` /
  `shared_deny_rules` emitted a `Write(<dir>/**)` rule beside every `Edit(<dir>/**)` for the
  operator's `~/.claude`, `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/gcloud`, `~/.wicked*` and the
  daemon's config dir — on BOTH carriers (`--disallowedTools` argv, the wrapped per-unit settings
  file, the ACP worker home's shared `settings.json` and per-session options). Claude Code
  (measured on 2.1.268) does not match `Write(path)` rules at all: every claude ballot's stderr
  carried 12 `Permission deny rule … Write(…) is not matched by file permission checks — only
  Edit(path) rules are` warnings, the rules cost ballot time, and an operator reading the settings
  file saw a stronger fence than existed. The engine now emits `Read` + `Edit` only (`Edit` covers
  every file-editing tool per the CLI), and a template's OWN `Write(<path>)` deny — templates may
  add denies, never remove one — is lifted as the `Edit(<path>)` form that enforces it
  (`enforceable_rule`); a bare `Write` (whole tool) is left as stated. Tests pin both generators,
  the argv carrier and the settings-file carrier free of `Write(<path>)`; the live-CLI check is
  documented on `enforceable_rule`.
- **Deliver lifts onto the current base and re-verifies after a lift; the creator's tree is
  restored on an evaluator mutation; the judge is named; ACP evaluators are read-only (#431;
  F-3R2-013 / F-3R2-010 / F-3R2-007 / F-3R2-009).** Four gaps the Phase 3 acceptance re-run
  found on one governed `bug` run. (1) The run branched from the registered clone's `HEAD`, five
  commits behind `origin/main`; the deliver script's rebase then conflicted on a generated file
  (`LIFT-CONFLICT`), the operator resolved it by hand, and the tree that was pushed was not the
  tree the repo-checks floor had verified. Now `create_worktree` fetches `origin` and bases a new
  run worktree on the remote default branch's tip when the clone is strictly behind it
  (`runBaseResolved {baseRef, baseCommit, localHead, behind, fetched, lifted, note}`; a clone that
  is ahead of/diverged from the remote keeps its `HEAD`, disclosed), and before the `deliver` tool
  phase runs the engine LIFTS uncommitted work on a stale base onto the remote tip in memory
  (`git merge-tree --write-tree`, git ≥ 2.38) — `deliverLiftEvaluated {outcome: unchanged |
  lifted | conflict | skipped | failed, baseRef, baseBefore, baseAfter, treeBefore, treeAfter,
  conflicts, note}`. A conflict fails the deliver unit with a `LIFT-CONFLICT` remedy naming the
  files and leaves the worktree exactly as verified; a lift RE-RUNS the repository's own checks on
  the lifted tree (`repoChecksEvaluated` for the deliver unit) and the push runs only when they
  pass; an apply-phase failure (`failed`) fails the unit closed rather than letting the script run
  on a partial tree — the deliver gate never pushes a tree that was not verified. A branch
  carrying its own commits is skipped (the deliver rebase replays that history, as before). THE
  RULE that makes the sentence true on every path (independent review F-433-001): the session
  records the VERIFIED TREE (`AgentSession::verified_tree` — the verify unit's guard after-tree
  once its checks passed, or a deliver re-verify's post-check tree, via `UnitEvidence::
  verified_tree`), and at deliver the worktree is snapshotted and the repository's checks run
  whenever its tree ≠ that record — `unchanged` and `skipped` included — so a retry after a
  failed re-verify, an operator's by-hand rebase, or a run with no verify phase is re-checked,
  never waved through; a lift that moved a lockfile forces a frozen `--ignore-scripts` install
  ahead of the checks and names the drift (F-433-003); the checks' own writes are caught by a
  post-check snapshot (F-433-002). Both `git fetch origin` calls are non-interactive
  (`core.askPass=`, `GIT_TERMINAL_PROMPT=0`, `ssh -oBatchMode=yes`) and killed at 120 s
  (F-433-004); a failed fetch skips the deliver lift rather than trusting cached refs. (2) On
  `evaluatorMutatedWorktree` the only choices were Approve — which re-baselined on the CURRENT
  tree, silently adopting the evaluator's edit — or cancel, and the engine's remedy was a shell
  command. The worker thread now restores the creator's tree itself (`HEAD` reset when moved,
  `read-tree --reset -u <beforeTree>`, added paths deleted, re-snapshot proven equal):
  `evaluatorMutatedWorktree` carries `restored` + `restoreError`, a `worktreeRestored {tree,
  head, discarded, suggestionRef}` event follows — the discarded edit is PINNED first under
  `refs/wicked/suggestions/<run>/<ord>/<attempt>` so it is never gc-pruned and the #432
  suggestion lane can read it (F-433-008) — the gate's `denialReason` says the edit was
  discarded, and the
  `awaitingHuman` prompt says Approve retries against the restored tree. (3) `gateEvaluated`
  names the layer-2 judge: `judgeCli` (the seat key) and `judgeDistinct` (identity-distinct
  rotation pick vs. the single-runner fallback; both `null` when no judge ran or on the bus path)
  — evaluator ≠ creator is auditable from `/runs/:id/events`. `AgentVerdict` gained
  `judge_cli`/`judge_distinct`. (4) On the ACP carrier the read-only posture applied only to the
  wrapped argv path (`--exclude-tools edit,write`); a pi evaluator not admitted to input
  governance was answered `allow_result` and rewrote the fix under review. Every
  `executes_code: false` unit's ACP turn now refuses write-class `session/request_permission`
  calls (edit/delete/move by ACP `kind`, or a write tool by name or verb-first prefix — pi's
  lower-case `edit`/`write` and the `str_replace_*` family included) with the agent's reject
  option, disclosed as `evaluatorToolCallDenied {cli, carrier: "acp", tool, kind, path,
  reason}`; and because an UNADMITTED adapter never asks (pi-acp executes with zero permission
  round-trips, codex-acp auto-resolves edits), a guarded unit on such a seat is routed to the
  wrapped carrier — where the read-only lever is an argv fact — with `acpFallback
  {fallbackKind: "read_only_requires_wrapped"}`; a lever-less seat there (agy, copilot) is
  GUARD-ONLY: the read-only instruction rides its prompt and the daemon line says so
  (F-433-009). `bash` stays (posture, not guarantee — the
  worktree guard remains the backstop, and its restore now runs for every exit status, re-attaches
  a switched/detached `HEAD` via the recorded `WorktreeSnapshot.head_ref`, and reports an unborn
  baseline honestly). The deliver command receives `WICKED_DELIVER_VERIFIED_BASE` (the verified
  remote-tip commit) so crew's script can refuse a base that moved after the re-verify. core-ts
  `index.d.ts` documents the new frames; the key sets are pinned by the binding's own tests.
- **Repo graphs live under the daemon state home; an in-tree `.codegraph/` is never adopted
  (#406; F-016 / F-024).** `registerRepo`/onboarding minted every repo's code graph under the
  OPERATOR's `~/.wicked-estate/repo-graphs/<key>` whatever `--db` said — two daemons on one host
  shared and clobbered graphs, `--db` did not relocate the data a customer backs up or isolates,
  and crew's diagnostics could not list the store — and, when the checkout happened to carry (or
  git-TRACK) `.codegraph/estate.db`, the "legacy-first" resolver adopted that file as the live
  graph and read-only onboarding wrote INTO the customer's tree (`git status` dirty; a
  `git checkout .` silently reverting the graph). Now ONE deterministic rule
  (`code_graph.rs` ADR): `$WICKED_ESTATE_REPO_GRAPH_ROOT` when set, else
  `<state home>/repo-graphs/<key>/estate.db` where the state home is the canonical parent of the
  engine's own `--db` (the actor binds it per thread from the store it was spawned on —
  `code_graph::StateHomeScope`, the `GOV_DB_PATH` idiom; the launchers pass their
  `operational_home`; the two off-actor readers `coverage_report_for_repo` / `graph_kinds_for_repo`
  take the daemon's store path), else the DEFAULT state home `~/.wicked-crew/repo-graphs` for a
  library caller that never spawned a `Core`. The resolver NEVER reads or writes a graph inside
  `root_path`: a checkout carrying `.codegraph/` gets its graph under the state home like every
  other repo and a new `findings` entry on its `RepoEntry` (`RepoFinding { code:
  "in_tree_code_graph_ignored", message, path }` — additive on the wire, re-derived on every read
  like `code_graph_db`, logged once at registration) telling the operator to delete / `git rm
  --cached` it. The sandbox grants follow: `classify_code_graph_db_at` recognises ONLY
  `<root>/<key>/estate.db` (the `CodeGraphHome::InTree` arm is gone — an in-tree-shaped
  `code_graph_db` widens no read or write boundary), and the grants are derived from the state home
  the launcher carries, so a custom-`--db` daemon grants exactly `<its state home>/repo-graphs/
  <key>/`. `repo-graphs` is registered in the state-home subtree fixture
  (`tests/fixtures/state-home-subtrees.json`, owner `engine`; crew mirrors it byte for byte), so the
  worker Read fence denies the subtree and a daemon that has indexed a repo is not refused at
  launch. **Migration, once, at boot:** a registered repo whose graph sits under the old
  `~/.wicked-estate/repo-graphs/<key>` and nowhere under the new root is copied through SQLite's
  online-backup API (page-consistent even for a WAL-mode db another connection holds open; the
  `rusqlite` `backup` feature) and logged one line per repo; the source is LEFT IN PLACE for the
  operator to remove once the new daemon is verified and an existing destination is never
  overwritten. The copy is crash-safe and bounded: it lands in `<key>/estate.db.migrating-<pid>`
  and is renamed onto `estate.db` only on `Done` (a boot killed mid-copy leaves nothing at the
  served path; the next boot sweeps the stray temp and copies again), a locked source, a
  restarting backup or 60 s of wall clock fail it closed, and a failed copy removes its temp so
  the repo simply re-indexes. **Repos indexed in-tree are not migrated** (an in-tree graph is never
  read): they come through the upgrade with no live graph — the record's finding says "no graph has
  been indexed under the state home yet — re-run onboarding (`POST /repos/:id/onboard`)" instead of
  asserting a live path, and the boot logs one such line per affected repo next to the migration
  notices. New public helper
  `repo_graph_root_for_store(db_path)` spells a daemon's root for out-of-process consumers. Repo
  side: wicked-interactive#213 / wicked-studio#220 untrack their `.codegraph/estate.db`.
- **Event `seq` stays monotonic across daemon restarts (core#408, F-035).** The durable per-run
  event log stamped `seq` from a process-wide counter that started at 0 with every daemon, so a run
  resumed after a restart recorded its new events with `seq` 0, 1, … while its history already held
  0–294 — and `GET /runs/:id/events`, which sorted by `seq`, returned the new events BEFORE the old
  ones. Every consumer taking the tail as "latest" (the studio now-bar, crew's relays, the
  acceptance poller) read the pre-restart `awaitingHuman` as current while the run had moved on.
  The first record a process writes for a run now continues from the largest `seq` already in that
  run's log (raised into the counter with `fetch_max` so other in-flight runs stay monotonic too),
  with the first-touch check, the seed, the stamp and the enqueue under one lock so concurrent
  callers cannot slip below the history; `seq` is therefore strictly increasing within a run for the
  run's whole life. That first post-restart record also carries `daemonRestarted: true`
  (envelope-only, like `ts`/`seq`; absent everywhere else) so a consumer can see the boundary
  instead of inferring it. The reader no longer sorts: for the append-only single-writer log, file
  order IS emission order, so a log a pre-fix engine wrote across a restart — a repeated or a gapped
  second `seq` run — reads back exactly as emitted instead of interleaved. Proven across a REAL
  process boundary: the e2e re-executes the test binary as the "restarted daemon", which approves
  the gate and finishes the run. core-ts: `runEvents` states the contract and the hand-authored
  `index.d.ts` gains `RecordedEventJson` (`ts`, `seq`, `daemonRestarted?: true`) with compile-time
  assertions in `types-test/`.
- **Council ballots run on the seat's worker home, not the daemon's `CLAUDE_CONFIG_DIR` (F-030;
  F-031, F-013).** `wicked-council`'s ballot spawn inherited whatever `CLAUDE_CONFIG_DIR` the daemon
  was started with (`hardened()` strips only `WICKED_*`): on a fresh install that is the
  never-signed-in dir garden is registered in, so every claude ballot exited 1 `Not logged in` and
  the seat was benched on every council (4-of-5 verdicts) while the ACP worker path — which sets the
  variable from the worker home — ran the same CLI fine; on a laptop with no such variable the
  ballots ran on the OPERATOR's `~/.claude` login by accident. ONE resolver now
  (`wicked_apps_core::spawn::{worker_home_base, worker_claude_config_dir, seat_claude_config_dir,
  claude_config_for_carrier}`: `$WICKED_WORKER_HOME` else `~/.wicked-worker`, joined `/claude` —
  ALWAYS absolute: an empty or relative override/home is refused as a config error, since three
  consumers would each resolve it against a different cwd; VALIDATED no-follow via the shared
  `refuse_symlinked_home`, so a planted `<worker home>/claude -> ~/.claude` link is refused for
  ballots exactly as for ACP workers; and CARRIER-AWARE via the shared `binary_is_claude` file-stem
  test — only a claude carrier gets a claude config dir, a codex/pi/copilot/opencode seat or bridge
  gets the variable STRIPPED, never an ambient claude config path). Used by the ACP worker spawn
  (`acp_runner::worker_config_home` delegates to it; `start_acp_process*` take `seat_is_claude`),
  the ballot spawn (sets `CLAUDE_CONFIG_DIR` on claude seats after `hardened()`, honours the same
  `WICKED_WORKER_INHERIT_OPERATOR_CONFIG` hatch — the const moved below the root too — and fails
  CLOSED when the dir cannot be resolved or validated) and the roster's claude `login_invocation`,
  which is now DERIVED from the resolved dir (`CLAUDE_CONFIG_DIR="<resolved>/claude" claude`; plain
  `claude` under the hatch; NO command at all when the dir is unresolvable — fail closed, no
  `$HOME/...` fallback) instead of the hard-coded `$HOME/.wicked-worker/claude` that sent an operator
  under `WICKED_WORKER_HOME` to sign in the wrong directory (`default_login_invocation` returns
  `Option<String>`). Seat-failure diagnostics (F-031): `SeatFailure` keeps the stdout TAIL (claude
  prints its refusal on stdout with stderr empty), stderr as HEAD+TAIL around an elision marker, and
  a classified `reason` (`SeatFailureReason::NotLoggedIn` ⇢ `not_logged_in`) judged over the
  UNTRUNCATED streams (`with_output`), so a signature past the 4 KiB cap still classifies;
  `SeatFailure::reason()` is renamed `summary()` and includes the class. Review round 2 hardening:
  the resolver also refuses `.`/`..` segments and walks EVERY component from the filesystem root
  to the leaf refusing planted (non-root-owned) symlinks — applied inside `worker_claude_config_dir`
  so every consumer gets the same validated path; the WRAPPED worker applies the same carrier
  decision (`execute_wrapped::exec` sets the worker home for a claude carrier, strips the variable
  for any other — wrapped claude no longer runs on the operator's login by accident); and an ACP
  launch reads its `[cli.acp]` transport and its seat identity off ONE registry record
  (`acp_launch_facts`; the unit path reuses its single `seat` read). The shared `binary_is_claude`
  carrier test follows the OS's executable lookup: case-insensitive on Windows (`CLAUDE.EXE`,
  `Claude.cmd` are claude there), exact elsewhere.
  `councilSeatFailed` gains ADDITIVE `stdout` and `reason` (`null` when unclassified) beside
  `stderr`/`detail` — wire shape change (additive) — crew/studio consume it via the next core-ts
  release; the crew roster consumer of `login_invocation` sees the resolved path. Persisted
  `seat_failures` written before this read with the new fields defaulted.
- **ACP input-governance admission is evidence-gated (#364).** ACP permission requests now enter
  the shared policy, boundary, marker, and conformance-claim evaluator only for an ACP adapter
  explicitly marked `acp_input_governance = true`; the capability defaults off and only the
  pinned Claude adapter is currently admitted. Governed turns on a CLI that HAS an ACP config but
  isn't admitted emit the `governanceUnenforced` audit event rather than silently appearing
  governed; a CLI with no ACP config at all stays silent here (it never touches the ACP path, so
  claiming otherwise would be a false disclosure — an adversarial review caught this against a
  live `clis.toml`, since several built-ins are commonly wholesale-overridden with no `[cli.acp]`
  block at all). A user ACP override that keeps an admitted built-in's binary and omits the
  capability inherits it (with a warning); explicit `false` and adapter swaps remain unadmitted.
- **Markdown steering import accepts custom-family rule ids** (#335). The `## Rules`
  item grammar widens from `PAT|POL-nnn` only to any `<UPPERCASE-FAMILY>-<suffix>` id
  (`OPS-CUSTOM-10`), every one of them valid in the rules CRUD too — the doc lane is now a
  disciplined subset of the CRUD id namespace instead of disjoint from it. `PAT-`/`POL-` stays the RESERVED namespace (strict
  `^(PAT|POL)-[0-9]{3,6}$` shape, prefix ⇔ `rule_type`, enforced per entry at the doc line);
  custom families infer `rule_type` from the doc's `enforcement_class` (`policy` ⇒ policy, else
  pattern) and carry full doc provenance (`path@sha#id`, `source_kinds: ["doc"]`) — the doc is
  the source. Malformed ids still fail loud per entry; the import-panel hint (the error text
  studio echoes verbatim) now teaches the widened grammar. INV-C1 re-documented as a SHAPE
  contract on the reserved namespace, not a lane split (STEERING.md format section updated).
- `required_deliverables` enforced at the result fold, not in one runner (#297 → #308).
- Failure-excerpt triage keeps the TAIL of the output, where the error usually is (crew#322 → #307).
- Seat failover keyed to phase idempotency, not input governance (#292 → #304).
- Resume re-provisions a reaped worktree before re-dispatching into it (#290 → #303).

- **Deliver refusals PARK instead of failing the run; an explicit run base for revising a pull
  request; the `bug` fix phase sweeps retired behaviour (DES-L9 r2 §5 PR-L9-core; crew #549 /
  #550 = F-RC1-010 / F-RC1-043 / F-RC1-061, core #432; BC-57..BC-60).** (a) `apply_step_result`
  gains ONE deterministic arm ahead of the environment-refusal and triage arms: a FAILED `deliver`
  Tool unit (`is_deliver_unit` — tool_cmd + phase id `deliver`) whose output does not carry the
  `LIFT-CONFLICT` strand marker is `Rejected` (`denial.source: deliver_refusal`, `denial_reason:
  "deliver refused on unit N: <head+tail excerpt>"`, the full transcript persisted), `stepFailed
  {workerError, detail: <the script's own words>}` fires, and the run PARKS at
  `awaitingHuman{gateKind: "escalation", ord: N, reviewingOrd: N}` — regardless of `human_confirm`
  (the API default `None` used to fall through to `sessionFailed`, a clean tree reaped to the
  branch, committed work with no recovery — the crew#432 class) and of `auto_deliver` (D-5's
  opt-out gates the PUSH, not the refusal); no LLM judge reads a deterministic refusal (0
  `failureTriaged`). Approve re-dispatches the deliver unit through `confirm_gate` (attempt bumped;
  the lift + re-verify run again first — no second deliver gate); Reject cancels and keeps the
  worktree. A `LIFT-CONFLICT` output keeps today's terminal path end to end (crew derives
  `completed` + `delivery: stranded` and offers the post-hoc lift). `deliver_lift.rs` hoists the
  marker into `LIFT_CONFLICT_MARKER` (the engine's own Conflict refusal formats through it).
  (b) `LaunchSpec.base_ref: Option<String>` (additive; core-ts `LaunchOptions.baseRef`) names a
  branch on `origin` — an open PR's head — that `repo::resolve_run_base` resolves AFTER its fetch as
  `origin/<base_ref>` and mints the fresh worktree from (`runBaseResolved{baseRef: "origin/<x>",
  baseCommit: <tip>, lifted: false, behind: 0, note: "explicit base — the launch named origin/<x>
  (revises a pull request)"}`); a ref that does not resolve, a non-name, or a clone with no `origin`
  FAILS the launch by name (`WorktreeFailed` → `sessionFailed` + `error` naming the ref and the
  `--single-branch` remedy) — never a silent fall-back to the default branch, which would push a
  duplicate PR. The run still lives on `wicked/<run>`; `None` = today's resolution. (c)
  `PhaseDef::instructions(..)` builder; `bug_def()`'s `fix` phase carries
  `BUG_FIX_SWEEP_INSTRUCTIONS` ("Update every consumer of behaviour this fix retires or changes:
  tests, docs, comments." — ≤ 90 ASCII bytes so the PTY carrier's 1000 B prompt keeps its intent
  headroom; the DES's longer wording did not), one line, folded onto the creator's prompt after
  ` ||| `; `workflows/bug.json` mirrors it; crew's `BUILTIN_WORKFLOWS.bug`
  carries the same literal. Tests: the arm (parks under `None` and under `auto_deliver`; a strand
  and a non-deliver Tool unit keep today's path), `repo.rs` explicit base (resolves / refused by
  name / not a name / no origin / `None` = today), the sweep literal + fold, and the real-engine
  launch test `tests/deliver_refusal_gate.rs` (deliver gate → approve → refusal → `escalation` gate
  → fix → approve → `sessionCompleted` with the unit re-dispatched at attempt 1; `base_ref` on
  `runBaseResolved` and the unresolvable-ref failure).

## [core-ts 0.7.1] — 2026-08-25

### Added
- **Project-scoped graph vouching** — a run in a project sees the project's graph when the engine
  can vouch for it (#299, review follow-ups #300).
- ACP bridge-death instrumentation for the crew#290 session-death hunt (#289).
- Engine-injected phase-scope preamble + pre-build code-change warnings on the plan path (#287).

### Fixed
- ACP inbound frames dispatched by **method**, not id alone — a permission request no longer ends
  the turn (#295).
- Seat failover walks the full roster; evaluator prompts bounded (#286).
- napi cross-compile: aarch64-linux built with the GNU toolchain (zig 0.13 rejected the erratum
  flag) (#301, #302).

## [core-ts 0.7.0] — 2026-08-19

### Added
- **Live unit output streaming + phase substance gate** (#279).
- Per-seat `login_invocation` for PTY-hosted sign-in (#278); persistent worker config home
  (crew#267, #277); seat failover, failed-run resume, worker reaping, death instrumentation (#275).

### Fixed
- **The evidence gate sees committed work** (core#280 → #281). `EVIDENCE_SCRIPT` now also counts
  commits the run branch carries beyond every non-`wicked/*` local branch; the layer-2 agent judge
  receives harness-derived worktree evidence (porcelain + run-branch `git log --stat`, capped);
  the phase-substance gate widened identically. The built-in floor pin moved to `e2e7af1db9e48454`
  (const, shipped defs, and any operator overlay must agree).
- ACP bridge auth refusal named instead of a silent death (crew#267 root cause, #276); agent-memory
  carve-out follows the resolved Claude config home (#273).

## [core-ts 0.6.3] — 2026-08-14

### Fixed
- Strip the pi RPC banner at capture and at the exit-0 arm (restores the FINDING-101 audit
  windows); surface stderr on seat death (#269, #271).

## [core-ts 0.6.2] — 2026-08-14

### Added
- Run archival — write off terminal runs without deleting evidence (crew#265 core half, #266).
- Filesystem boundary armed on the ACP path (#263).

### Fixed
- System-temp scratch writes advisory + worker TMPDIR kept in-boundary (#265).

## [core-ts 0.6.1] — 2026-08-14

### Added
- Launcher-declared `extraWriteRoots` launch option (core#259, #261).
- ACP elicitation maps, Rust half (core#234 reland, #258).

### Fixed
- `write_lock` held around every ACP `proc.stdin` write (FINDING-254, #257); ACP tool name resolved
  from `toolCall.name` before `toolCall.title` (core#100, #247).
- Coverage gate requires at least one genuinely resolved requirement (#251); bus-path fail-closed +
  evaluator≠creator wire contract (P9, #250); warn when evaluator≠creator separation cannot be
  enforced (#248); `feature/test` workflows armed with `evidence_floor()` (#256).
- Estate deps bumped 0.14.3 → 0.14.5 (#252).

## [core-ts 0.6.0] — 2026-08-12

### Added
- **Project model** — projects + memberships + durable interaction requests (DES-PROJECT-001, #246).

### Changed
- Depend on wicked-estate via crates.io versions, not path (#245); napi release pinned to the
  estate release tag (#244).

## [core-ts 0.5.0] — 2026-08-10

### Added
- **A run consumes the repo's estate graph** — ACP parity + repo-scoped graph surface (core#122,
  #240); `ToolInvoked` observability event (FINDING-046, #239); cache-token breakdown on
  `cliUsage` (FINDING-012, #223); domain graph persisted into estate.db with a read boundary for
  governed extraction (#213, #237).

### Fixed
- Coverage gate recomputes from the store — never trusts the creator's `coverage-report.json`
  (#230); repo coverage computed over the repo's own graph (FINDING-009, #225); content-free
  requirement accounting denied (#210).
- Filesystem boundary extended to Bash write targets, with `/dev/null`/fd-dup and glued-separator
  fixes (FINDING-045, #226–#228); advisory boundary READ deny unblocks unattended governed runs
  (core#219, #220); a governed worker's write into its own `~/.claude` tree is advisory, not fatal
  (#236).
- One canonical `humanConfirm` parser that fails closed (FINDING-019, #224); single-seat roster
  short-circuits the council (FINDING-010, #222); transient single-shot worker failures retried
  (#216); `register_repo` root canonicalized (core#214, #221).
- Reverted the first ACP elicitation landing (#212 → #233); re-landed later in 0.6.1.

## [0.4.0] / [core-ts 0.4.1] — 2026-08-05

Joint release (#198; the engine bump carries no separate git tag — `core-ts-v0.4.1` is the release
commit).

### Added
- **An installer that verifies what it installed** — deploy step probes the deployed binary
  (FINDING-081, #195, #198).
- Requirement-string concentration reported in coverage (FINDING-131, #180).

### Fixed
- **Version-lock between the engine and the gate-hook CLI** (core#167, #181): the gate refuses a
  protocol-mismatched hook, keyed on the binary's identity, not its path (FINDING-083, #194).
- Coverage validator measures the REPO's graph, not the actor's (FINDING-091, #196); a coverage
  report over zero behavior-bearing nodes is not a pass (FINDING-009, #190); coverage gets its own
  store carrier (core#166, #182).
- A denial names what it MEASURED (FINDING-092, #197); skipped workflows and governance DENYs say
  WHY (#191); claims stamped from the wall clock (FINDING-017, #192); evaluator contradicting its
  own verdict fails closed (FINDING-085, #188).
- Installed workflow defs with an unknown pin refused at dispatch (#187); tool-call paths outside
  the unit's boundary refused (FINDING-045, #189); each run's own repo bound into its Tool phases
  (FINDING-075, #179); runs left `executing` with no worker announced (core#124, #183); validator
  seat rotation past a seat that cannot run (core#132, #185); estate `ValidationClaim` adopted,
  pin moved off a stale tag (FINDING-078, #184).

## [core-ts 0.4.0] — 2026-08-04

The E2E-campaign hardening wave (FINDING-0xx series from the 15-repo corpus).

### Added
- Policy/conformance-rule **retirement** (FINDING-038, #149).
- Deterministic **evidence floor** on the built-in Evaluator phases, extended to the shipped
  drop-ins (#154, #177); replacement workflows may not silently remove a validator pin (#155);
  shipped drop-in's validator seeded on the plan path (FINDING-066, #164).
- One hardening chokepoint for every process spawn (#168); cross-artifact constants pinned in
  lockstep tests (#171).

### Fixed
- **Operational store kept out of every worker's reach** (FINDING-067, #165) — the deliberate
  enforcement/discovery store split later formalized as the fan-out contract.
- Worker CLI config isolated from the operator's (FINDING-047/045, #153).
- Council: quorum counted, a panicked council no longer takes the run with it (FINDING-026, #151);
  a vote is the option it names (FINDING-056, #158); three timing budgets measured for real
  (FINDING-040, #150); dispatch budget real, correct, affordable (#147).
- Validator: "could not run the check" no longer reported as "the check said no" (#156); the
  judge-prompt reason kept (FINDING-064, #163); a governed unit that cannot be armed says so
  (FINDING-063, #162); governed units refuse ungovernable ACP paths (FINDING-060/061, #161).
- Abandoned chat sessions reclaimed — idle TTL, pool cap (FINDING-027, #152); cached input tokens
  counted on the wrapped path (FINDING-058, #159); worktree existence verified, not inferred
  (FINDING-059, #160); dead `repo-graph` workflow deleted (FINDING-070, #175); onboarding's
  unpassable `domain` phase dropped (FINDING-068, #174); one spelling for a repo's code graph
  (FINDING-069, #172).

## [core-ts 0.3.0] — 2026-07-30

### Added
- **Chat sessions** — warm ACP seat pool + parallel group fan-out (core#13, crew#165, #134).

## [0.3.1] / [core-ts 0.2.1] — 2026-07-28

### Fixed
- Launch preflight is synchronous at `LaunchRun`, covering Tool-executor phases (#120 → #121,
  #123); onboarding `domain` phase runs domain-graph, `--help` guarded (#125).
- Plugin-skill invocation form + Unknown-command no-op tripwire (#126 → #127); banner-tolerant
  validator verdict parse via keyword-alone contract lines (#128 → #129).

## [0.3.0] / [core-ts 0.2.0] — 2026-07-27

### Added
- **Full-roster ACP** — native copilot stdio + native opencode ACP, registry fixes, governed
  fall-through for non-claude CLIs, adapter provenance docs, Windows `.cmd` launcher shims
  (#109–#111).
- **Live council deliberation** — events, seat lenses, 75% approval bar, runoff ballots (#108);
  votes parallelized + distribution-thread panics guarded (#107).
- Agent-judged failure triage (#115); environment-refusal escalation ladder — auto-grant, else
  bubble to operator (#114); external-transform assumption capture (#116); PTY stall detection +
  `collab` built-in workflow (#117).

### Fixed
- Usage parsed from the ACP prompt result — Burn panel no longer empty for ecosystem adapters
  (#113); operator messages delivered to ACP-backed runs (#112).

## [0.2.0] — 2026-07-21

### Added

- **P0→P3 orchestration pipeline (P4a partially complete)** — `WorkflowDef` JSON-driven execution: plan → distribute → govern → resume. Single-writer store actor with `Command`/`CoreEvent` API; no SQLite races from competing readers. (ISS-009 dual-cursor drift deferred to P4a; see Known open items.)
- **napi-rs TypeScript bindings** (`crates/wicked-core-ts`) — `launchRun`, `subscribe`, `confirmGate`, `sessions`, `sessionsDetail`, `workOutput`, `registryRoster`, `registerWorkflow`, `listPolicies`, `listConformanceRules`, `listClaims`, `upsertPolicy`, `getCoverageReport`, PTY terminal methods. Ships as platform-native `.node` binaries for macOS x64/arm64, Linux x64/arm64, Windows x64 via `napi-release.yml`.
- **Multi-platform CI** — `ci.yml` `check` job extended to 3-OS matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`). Unix-gated tests (`#[cfg(unix)]`) skip cleanly on Windows.
- **wicked-apps-core Postgres backend** — store seam `&mut dyn GraphStore` + concrete `AnyStore` owner + `open_store_any`/`--features postgres`. Postgres round-trip tested in CI (`postgres-parity` job).
- **Output-governance observability** — full EVT-001..016 event wave: `WorkflowSelected`, `WorkerSessionStarted/Reused/Closed`, `AcpSessionStarted/Fallback`, `UnitContextInjected`, `UnitOutputCaptured`, `UnitReworkAmended`, `StepFailed`, `CrashRecoveryRedrive`, and governance-deep events (EVT-008..011, EVT-016).
- **Campaign scheduler** (`DES-CAMPAIGN-001`) — DAG-based multi-session orchestration with crash-resume for stranded campaign nodes.
- **PTY terminal sessions** (`DES-TERMINAL-001`) — interactive PTY capability with backpressure hardening; exposed via napi binding.
- **Workflow drop-in JSONs** — pre-built `chat` and `onboarding` sub-workflow definitions loadable via `registerWorkflow`.
- **Blind capability routing** — council voters never see CLI names; `AgenticCli` opaque to the router.
- **Worker message injection + unit reassignment** — `core#92` worker API: inject a message mid-run or reassign a unit to a different worker.
- **Gate-hook exe resolution** — correct path resolution when loaded as a napi-rs addon (`#95`).
- **Campaign crash-resume hardening** — running campaign nodes no longer stranded on resume (`374accc`).

### Fixed

- **ISS-001 Actor lifecycle** — actor thread now terminates when all `Core` handles are dropped: `ShutdownGuard` + `Command::Shutdown` + drain in-flight workers before exit. Test: `actor_shuts_down_when_last_core_drops`.
- **ISS-002 Idempotency** — duplicate `StepOutput` for an already-applied unit is discarded with no store change: four guards in `apply_step_result` (terminal status + cursor + attempt); stale result returns `StepApplied::Stale`.
- **ISS-003 Gate-hook read-only** — hook subprocess uses `open_store_ro` (`SQLITE_OPEN_READONLY`); no WAL/DDL; no `SQLITE_BUSY` from hook path.
- **ISS-004 Governance deny-mid-run** — a denied unit produces terminal `SessionStatus::Failed` (not `Completed`); subsequent units do not run.
- **ISS-008 Crash+resume cursor** — `resume_run` re-dispatches from `session.unit_ix` only; `FastRunner` fixture asserts `*ran == vec![1]` (not a full re-run from 0).
- Council distribution moved off actor thread (ISS-006): council vote no longer freezes the single-writer actor for the full vote duration.
- Git worktree creation moved off actor thread.
- `finalize_run` correctly propagates governance outcome for the interactive engine path.
- PTY terminal teardown hardened against backpressure races.
- `ThreadsafeFunction` lifecycle bugs in the napi binding repaired.
- `cross_language_roundtrip` test correctly marked `#[ignore]` (requires node + sibling wicked-bus; run with `--ignored`).

### Known open items (deferred)

- **ISS-007** (MEDIUM) — P0 SQLITE_BUSY test does not create real writer-writer contention; deferred.
- **ISS-009** (MEDIUM) — Dual-cursor drift between `workflow.current_index` and `session.unit_ix` on denial; deferred to P4a.
- **ISS-010** — crates.io publication blocked by path dependency on `wicked-estate-store` and four `publish = false` vendored crates; resolves when estate publishes.
