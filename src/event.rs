//! The live event stream. Replaces the (largely aspirational) apps-core event catalog with a
//! stream that consumers actually subscribe to — so the UI watches work happen instead of polling
//! the store on a timer.

/// Why a unit step failed — worker-reported kinds plus core-side vetoes (extensible for future
/// tool / govauth errors).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StepFailureKind {
    /// The CLI worker process itself failed (non-zero exit, crash, or no output).
    WorkerError,
    /// The CLI refused its ENVIRONMENT (untrusted directory, missing TTY, folder-trust
    /// prompt) rather than failing the work itself. Emitted when the escalation ladder
    /// engages: the detail names the action taken — an automatic trust-grant retry on
    /// the same CLI, or a pause for the operator's decision.
    EnvironmentRefused,
    /// CORE's phase-substance gate vetoed the fold: the worker ran fine and reported Ok, but a
    /// governed Creator/Neutral phase produced nothing reviewable (near-empty prose, untouched
    /// worktree). Distinct from [`Self::WorkerError`] so consumers that treat `workerError` as
    /// "the CLI worker process failed" (e.g. seat-health failover) never punish a healthy seat
    /// for a governance rejection.
    SubstanceRejected,
    /// (core#744) The engine's own turn ceiling fired — `WICKED_UNIT_TIMEOUT_SECS`, lowered to
    /// the plan step's `budget_secs` when it set one — before the seat finished its turn. The
    /// work is in the worktree, unjudged; the seat is not dead (the same tree may have passed the
    /// floor on an earlier attempt) and the ceiling is most often a host-load artefact, so this is
    /// kept apart from [`Self::WorkerError`]: seat-health must not bench the seat, and a skin must
    /// not read it as a refusal or as the operator's cancel. Pairs with
    /// `unitOutputCaptured.stepStatus: "timed_out"` on the same attempt and the `failure` gate
    /// that follows (`awaitingHuman.gateKind: "failure"`).
    TimedOut,
}

/// (core#1444) A rule skip carried by a judge re-run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RerunSkip {
    pub rule_id: String,
    pub reason: String,
    pub by: String,
    pub evidence_key: String,
    pub instruction: Option<String>,
}

/// One prior unit whose output was injected into a receiving unit's ACP context (EVT-007).
/// Content is intentionally absent — only identity and size are carried to avoid doubling volume.
#[derive(Debug, Clone, PartialEq)]
pub struct InjectedContext {
    /// The prior unit's ord.
    pub ord: u32,
    /// The CLI label used in the prompt block (e.g. `"[codex — unit 2]"`).
    pub label: String,
    /// Byte length of the injected output (for size debugging; not the content itself).
    pub output_bytes: usize,
    /// (core#554) Byte length of the block AS THE WORKER RECEIVED IT — after the carriers' shared
    /// prior-context clip ([`crate::execute_wrapped::clip_prior_output`]). Equal to
    /// `output_bytes` unless [`clipped`](Self::clipped).
    pub delivered_bytes: usize,
    /// (core#554) The block was clipped (head + tail kept, elision marked) before the worker saw
    /// it — an operator note on a rework can be one of them, so a client comparing the amend
    /// length against `outputBytes` alone would miss the truncation.
    pub clipped: bool,
}

impl InjectedContext {
    /// An item whose delivered size is not yet known — [`Self::deliver`] sets it once the whole
    /// block's count (which sizes each share) is.
    pub fn new(ord: u32, label: String, output_bytes: usize) -> Self {
        Self {
            ord,
            label,
            output_bytes,
            delivered_bytes: output_bytes,
            clipped: false,
        }
    }

    /// (core#554) Record what the worker receives of `output`, one of `count` prior blocks.
    pub fn deliver(&mut self, output: &str, count: usize) {
        let delivered = crate::execute_wrapped::clip_prior_output(output, count);
        self.clipped = delivered != output;
        self.delivered_bytes = delivered.len();
    }
}

/// (core#468) The BASE skill directive a dispatch carries — the run's role-keyed discipline
/// skill (`WorkUnit::base_skill_ref`) and the `§<role>` section the unit was told to follow
/// (`creator` | `evaluator` | `neutral`). Rides [`CoreEvent::UnitDispatched`] as `baseSkill`
/// (`null` when the run declares none) so crew/studio can disclose "discipline: <name> §<role>"
/// per unit; the generation it is handed from is the same unit's `skillsSnapshotHanded.gen` —
/// the handoff is the one place the generation is known truthfully (a cached ACP session keeps
/// the one it was opened with, whatever `current` points at by then).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BaseSkill {
    /// The skill's frontmatter name as the def/config spells it (`wicked-garden-governed-worker`).
    pub name: String,
    /// The role section: `creator` | `evaluator` | `neutral` (`PhaseRole::token`).
    pub role: String,
    /// (#479, DES-L4 PR-⑥) Whether the seat is actually HANDED the discipline: `true` when the
    /// seat's CLI has a per-launch skills lever (`SkillForm` ≠ `Unloaded`) on BOTH carriers'
    /// identity resolutions (`acp_seat_identity` / `wrapped_seat_identity` — routing cannot know
    /// which carrier a launch takes, so their agreement is the honest answer) — intake
    /// (`admit_base_skill`) already proved the admitted generation holds the skill, else the
    /// launch was refused — so the directive names a skill the seat can invoke; `false` for a
    /// lever-less seat (agy) or one the two carriers would disagree about (copilot behind a
    /// separate ACP bridge, a `clis.toml` override, an ad-hoc template): the run only NAMED the
    /// discipline. Additive on the wire (`baseSkill.handed`; api-types `BaseSkill.handed?: boolean`).
    pub handed: bool,
}

/// One phase of a seat's arm ([`CoreEvent::SeatArmTimed`]): its name, how long it took, and what
/// it moved (a copy-in's size), when that is worth saying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmPhase {
    pub name: String,
    pub ms: u64,
    pub detail: Option<String>,
}

/// An event emitted by the core runtime as work progresses. Cheap to clone (fanned out to every
/// subscriber). The taxonomy mirrors the plan → distribute → execute → evidence pipeline; P1 emits
/// only `Heartbeat` (the rest land when the pipeline is lifted in P2).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum CoreEvent {
    /// Liveness tick (also the P1 proof that subscribe→emit works end to end).
    Heartbeat,
    /// (ASK-K4) The five `Chat*` variants below belonged to the warm chat pool, which is gone: no
    /// engine path emits them any more. They stay on the wire type only until crew drops its
    /// `chatClosed` consumers, so a consumer's type union does not break on the pin bump.
    ///
    /// A chat seat's warm ACP session is ready to receive messages (crew#165 / core#13).
    ChatSessionReady { chat: String, cli_key: String },
    /// A chat seat's session could not start (or died); the seat is out of the group
    /// until re-opened. `reason` is operator-facing.
    ChatSessionFailed {
        chat: String,
        cli_key: String,
        reason: String,
    },
    /// A streamed token/delta from one seat's in-progress chat reply.
    ChatDelta {
        chat: String,
        cli_key: String,
        text: String,
    },
    /// One seat's completed reply to a chat message (terminal per message × seat). `usage`
    /// (DES-L5, additive — wire `usage: {...} | null`): the turn's token/cost burn when the bridge
    /// reported one; `None` on bridges that emit no usage (pi, agy). Mirrors `CliUsage`'s fields.
    ChatReply {
        chat: String,
        cli_key: String,
        text: String,
        ok: bool,
        usage: Option<crate::workflow::Usage>,
    },
    /// The chat's warm sessions were closed and their processes reaped.
    ChatClosed {
        chat: String,
        /// Why — `"requested"`, `"idle"`, or `"pool_cap"`.
        ///
        /// Required, not optional: the daemon now closes chats on its own, and a client that saw
        /// only `chat` could not tell a reclaim from an operator's own close — it would report the
        /// reclaim as a chat that disappeared for no reason.
        reason: String,
    },
    /// A session was created and planning began.
    SessionStarted {
        session: String,
        problem: String,
        workflow_id: Option<String>,
        cli_count: u32,
        governed: bool,
        entity_mode: String,
        /// (core#850) The run's assurance contract: `{mode: "full"|"reduced", required: [...]}`.
        assurance: crate::assurance::RunAssurance,
    },
    /// A work unit was planned (one per decomposed piece).
    UnitPlanned {
        session: String,
        ord: u32,
        description: String,
        stage: String,
        role: String,
        gate: String,
        skill_ref: Option<String>,
        has_validator_pin: bool,
        executor_type: String,
    },
    /// A CLI was assigned to a unit (council, degraded fallback, or tool executor).
    UnitDistributed {
        session: String,
        ord: u32,
        cli: String,
        routing_method: String,
        agreement_pct: Option<u8>,
        returned: Option<u32>,
        /// Seats convened for the council that produced this assignment. `returned` on its own
        /// cannot say whether the quorum held, and `agreement_pct` is a ratio over `returned`.
        seated: Option<u32>,
        dissent: Option<u32>,
        degraded_reason: Option<String>,
        /// WHY the candidate seats were narrowed BEFORE the council voted (core#401): the unit's
        /// `skill_ref` (or a transitive mandate) is `portable: false` in the handed skills
        /// snapshot — or the root is the Claude-only live-cache fallback — so only a claude seat
        /// could be handed it, and the council chose among those. `None` (wire `null`) when every
        /// roster seat was a candidate. Additive: `routing_method` and its fields read exactly as
        /// before; a one-candidate narrowing is the truthful 1-of-1 `council` verdict.
        seat_constraint: Option<String>,
        /// (core#461, core#591) The evaluator≠creator DISCLOSURE as a field; `None` (wire `null`)
        /// when there is nothing to disclose. Two values:
        ///
        /// * `Some("creator_seat")` — a review/test unit STAYS on a seat that built what it checks
        ///   because no eligible seat distinct from the builders admits it.
        /// * `Some("same_cli_instance")` (core#591) — the unit IS on a seat distinct from every
        ///   builder seat, but that seat runs the SAME CLI as a builder (`claude#2` grading
        ///   `claude#1`). Instance distinctness removes the creator's context, not the model's
        ///   blind spots; a consumer that treats it as a model-distinct evaluator is accepting a
        ///   degraded gate, so it is on the wire rather than assumed away. `creator_seat`
        ///   dominates when both would apply.
        ///
        /// The paragraph below is about `creator_seat` only.
        ///
        /// (core#850) `creator_seat` reaches the wire only on a run whose assurance contract does
        /// not enforce `distinct_evaluator` — a `reducedAssurance` launch, or a workflow whose
        /// `required_instruments` omits it; every other run refuses it at distribution.
        ///
        /// The roster is always BENCH-FREE when this is set (core#560/#567): a bench that leaves a
        /// review/test unit no distinct seat REFUSES the plan instead, so that case never reaches
        /// the wire. Three shapes set it — a one-seat roster; a roster whose every seat was
        /// assigned a Build/Recon unit; and one whose only non-builder seats the unit's skills
        /// refuse. `degraded_reason` does NOT name this: the field is the disclosure, and the seat
        /// the unit stays on is therefore always a still-eligible one (see
        /// [`crate::distribute::Distribution::distinctness_fallback`]). Additive; emitted
        /// unconditionally, the `degraded_reason` rule.
        distinctness_fallback: Option<String>,
        /// (core#810) How the unit's worker pool (one creator plus `pool − 1` monitors) was
        /// filled: `{requested, seated, monitors, missing, shortfall}`; `None` (wire `null`) for a
        /// pool of 1 and a tool unit. A pool larger than the signed-in instances is seated short
        /// and disclosed here, never refused. Additive; emitted unconditionally.
        pool: Option<crate::domain::PoolSeating>,
    },
    /// (DES-STANDIN-001 §5.1) A stand-in was seated for an independent role, before anything was
    /// dispatched on it: `binding` is the persisted record, `label` its stamp in words.
    StandInSeated {
        session: String,
        ord: Option<u32>,
        binding: crate::standin::StandInBinding,
        label: String,
    },
    /// (DES-STANDIN-001 §3.8) A person consented to stand-ins mid-run, at a `stand_in_needed`
    /// gate: the run's contract now carries the consent.
    StandInsGranted {
        session: String,
        ord: u32,
        consent: crate::standin::StandInConsent,
    },
    /// The council was convened to pick a CLI for a unit (distribution vote started).
    CouncilConvened {
        session: String,
        ord: u32,
        /// Roster keys polled for this vote.
        clis: Vec<String>,
    },
    /// A deliberation ballot landed BELOW the approval bar — the council is running a
    /// runoff round where every seat sees the tally + dissent (governance as conversation).
    CouncilDeliberated {
        session: String,
        ord: u32,
        /// The completed ballot number (1-based).
        round: u32,
        agreement_pct: u8,
        /// The approval bar the council must reach, as a percent.
        needed_pct: u8,
        votes: u32,
    },
    /// One convened seat produced no vote — the named dispatch branch plus what the CLI wrote.
    ///
    /// The council used to collapse ten distinct failure branches into a bare "no vote", so a
    /// 92.6% degradation rate had no signal to diagnose it from. Every no-vote emits one of these.
    CouncilSeatFailed {
        session: String,
        ord: u32,
        /// The ballot the seat failed on (1-based).
        round: u32,
        /// The roster key of the seat.
        cli: String,
        /// Which dispatch branch was taken (`spawn_failed`, `non_zero_exit`, `timed_out`, …).
        kind: String,
        /// The process exit code, when the process ran to completion.
        exit_code: Option<i32>,
        /// Captured stderr, truncated. The artifact `run_in_isolation` used to discard.
        stderr: String,
        /// The TAIL of captured stdout, truncated (F-031). claude prints `Not logged in · Please
        /// run /login` on STDOUT and exits 1 with stderr EMPTY, so an event carrying stderr alone
        /// said nothing about why the seat failed.
        stdout: String,
        /// The OS/IO error text, where the branch has one.
        detail: String,
        /// The classified cause when the seat's own words matched a known signature
        /// (`not_logged_in`; F-7R3-001: `quota_exhausted`, and `not_installed` for a `NotFound`
        /// spawn; core#670: `approval_unavailable`), `None` (wire `null`) otherwise — emitted unconditionally, the same
        /// "unknown" rule as every other `Option` on this stream.
        reason: Option<String>,
        /// How long the seat ran before failing. A spawn error costs ~0 ms; a timeout costs the
        /// whole budget. Without this the two are indistinguishable in the event stream.
        latency_ms: u64,
    },
    /// The council reached a verdict for a unit's assignment vote.
    CouncilVoted {
        session: String,
        ord: u32,
        consensus: bool,
        agreement_pct: u8,
        votes: u32,
        /// Seats convened. `votes` alone cannot distinguish a unanimous council from the one
        /// survivor of a collapsed one, and `agreement_pct` is computed over `votes`.
        ///
        /// `None` (wire `null`) means the emitter did not report one — the same "unknown" that
        /// [`CoreEvent::UnitDistributed`] carries, so a consumer has ONE rule for the field rather
        /// than a sentinel `0` on one event and a null on the other. Never inferred from `votes`:
        /// that would report every collapsed council as a complete one, which is the defect this
        /// field exists to expose (FINDING-026 D; review on #151).
        seated: Option<u32>,
    },
    /// A unit's execution started.
    UnitExecuting { session: String, ord: u32 },
    /// A live chunk of a unit's CLI output, streamed AS the subprocess produces it (P8 live output).
    CliOutputDelta {
        session: String,
        ord: u32,
        chunk: String,
    },
    /// A COALESCED span of a unit's live output — the throttled sibling of [`CliOutputDelta`],
    /// which never leaves the process (excluded from the durable log, too chatty to relay).
    /// Coalesced per unit at the actor's emit point (at most one flush per 500ms, or immediately
    /// at 2KB pending; each `text` at most 2KB: a larger flush arrives as consecutive deltas of the
    /// same attempt, in order, and only a single flush past 16KB is head+tail elided first — see
    /// [`crate::output_throttle`]), so this stream is cheap enough to log durably and relay
    /// off-process. `attempt` mirrors
    /// [`UnitDispatched`]: a consumer can drop output belonging to a superseded attempt after a
    /// re-dispatch.
    UnitOutputDelta {
        session: String,
        ord: u32,
        attempt: u32,
        text: String,
    },
    /// The governance gate decided for a unit (`allow=false` means a structural veto).
    GateDecided {
        session: String,
        ord: u32,
        allow: bool,
    },
    /// (core#1038) A stale answer was refused without changing state. Emitted once
    /// by ConfirmGate for a `gate_changed:` error; `ord` names the currently open row,
    /// or is null when no row is open. Expectations are null when the caller omitted them.
    GateAnswerRefused {
        session: String,
        ord: Option<u32>,
        expected_ord: Option<u32>,
        expected_plan_rev: Option<u32>,
        reason: String,
        by: String,
    },
    /// (DES-STUDIO-COCKPIT-001 §3 B1) The gate's DEPTH alongside `GateDecided`: the criterion gated,
    /// whether the deterministic (layer-1) floor passed, the agent (layer-2) judge's verdict + reasoning
    /// when one ran, the evaluator≠creator second-pass result, and the final `combined` decision
    /// (deny-dominance over ALL layers). Emitted just before `GateDecided`; `GateDecided{allow}` is
    /// retained for back-compat and carries the same bool as `combined`.
    ///
    /// HONESTY (M5): `has_deterministic_floor` is `true` iff a deterministic instrument gated this
    /// unit — a pinned validator, the engine-run repo checks (F-039, `RepoChecksEvaluated`), or
    /// both. When `false` the phase is UNGATED — nothing deterministic ran — so `criterion` is
    /// `None` (the unit description is NEVER relabeled a "criterion") and `deterministic_pass` is
    /// vacuous (there was no floor to pass). `criterion` is `Some` only when
    /// `has_deterministic_floor`, and names every instrument that ran (pinned validator's criterion,
    /// then the repo-checks criterion, `; `-joined). The worktree guard (F-036) is a BOUNDARY, not a
    /// floor: it never sets this flag and surfaces only as a denial (`denial.source ==
    /// "worktree_guard"`) plus its own `EvaluatorMutatedWorktree` event.
    ///
    /// HONESTY (S2): `evaluator_pass` surfaces the evaluator≠creator second pass — `Some(false)` when
    /// that layer denied (even though `deterministic_pass == true` and no agent judge ran), `Some(true)`
    /// when it approved, `None` when it did not run. `denial_reason` carries the WINNING denial's reason
    /// whenever `combined == false`, so the record can never read "det pass + agent none + combined
    /// false" with no visible denying layer.
    ///
    /// HONESTY (FINDING-025): `evaluator_policies` lists the policy ids that were APPLICABLE to the
    /// unit's eval phase — the second pass's SELECTION, not the subset whose triggers fired. It is
    /// the layer-3 analogue of `has_deterministic_floor`: that flag exists so a vacuously-true
    /// `deterministic_pass` is not misread as an enforced pass, and `evaluator_pass` has exactly the
    /// same failure mode. The policy engine runs on every unit and default-allows on an EMPTY
    /// SELECTION (no policy declared `applies_to` this phase), so `Some(true)` alone cannot
    /// distinguish "a policy examined this unit and approved it" from "no policy applied at all".
    /// The distinction is selection, not triggering: a selected policy whose trigger found nothing
    /// to deny DID examine the unit and is listed — that allow is genuine enforcement. An EMPTY list
    /// with `evaluator_pass == Some(true)` is the other case — the unit was effectively UNGATED by
    /// this layer, and no consumer may present it as governed.
    GateEvaluated {
        session: String,
        ord: u32,
        criterion: Option<String>,
        has_deterministic_floor: bool,
        deterministic_pass: bool,
        agent_verdict: Option<String>,
        agent_reasoning: Option<String>,
        evaluator_pass: Option<bool>,
        /// Policy ids applied by the evaluator second pass. Empty ⇒ default-allow (see HONESTY above).
        evaluator_policies: Vec<String>,
        denial_reason: Option<String>,
        /// The MACHINE-READABLE twin of `denial_reason` (usability review #1): source layer, firing
        /// rule ids, recording claim id, denied tool. `Some` only when `combined == false` and a
        /// denying layer was identified. Additive — consumers of the prose keep working.
        denial: Option<crate::domain::UnitDenial>,
        combined: bool,
        /// (F-3R2-007, core#431) WHO rendered `agent_verdict`: the council seat key the layer-2
        /// judge ran under, so "evaluator ≠ creator" for this gate is auditable from the event
        /// stream alone (compare with the unit's `unitDistributed.cli`). `None` whenever no judge
        /// ran (`agent_verdict == None`) — and on the bus-mediated path, where the evaluator
        /// daemon's seat is not reported back.
        judge_cli: Option<String>,
        /// Whether that judge seat was IDENTITY-DISTINCT from the work's author (and the
        /// deterministic validator's) — `Some(true)` for the rotation pick, `Some(false)` when the
        /// judge fell back to the single default runner (prompt-only independence; see
        /// `validator::AgentVerdict`). `None` when no judge ran or the seat is unknown.
        judge_distinct: Option<bool>,
        /// (F-7R2-005, wave 6) `true` when NOTHING gated this unit: no deterministic floor (no
        /// pinned validator, and the repo-checks floor did not apply — the worktree tree was not
        /// changed by an agent unit, or the run is unbound), no agent judge, and an EMPTY
        /// evaluator-policy selection — the exact default-allow shape run b86c14c1 passed seven
        /// times. A consumer must render it as UNGATED, never as "pass"; the narrator must never
        /// say "checks ran" without a `repoChecksEvaluated` for the same unit. Additive.
        ungated: bool,
        /// WHY, when `ungated` — each absent layer and its cause ("no judge: no eligible judge
        /// seat distinct from creator `claude` (roster: claude; benched: codex (signed out))").
        /// `None` (wire `null`) when gated.
        ungated_reason: Option<String>,
        /// (wave 6, review FL-1) WHY the deterministic layer is absent on an AGENT unit, populated
        /// whenever `has_deterministic_floor` is `false` — judge or no judge: "the unit left the
        /// worktree tree unchanged", "an unbound run", "a def phase that delegates verification to
        /// a later verified_evidence phase". Also, floor or not, what a floor's verdict rests on
        /// when it is not a fresh full run (a carried result, waived checks), and "the unit
        /// changed the worktree tree but the repo checks could not run — no OS write boundary
        /// could be armed for the checks (…)" for the default floor on a host with no boundary,
        /// beside a pinned validator too (core#2164). `None` for a fresh floor verdict with
        /// nothing to add (a floor that refused to start and denied says so in `denial_reason`).
        /// A Tool unit has no note of its own; a deliver Tool's re-verify can still add the
        /// floor's disclosures.
        floor_note: Option<String>,
        /// (wave 6, review FL-2) WHY no agent judge was convened for a unit that WANTED one (its
        /// tree changed, no pinned validator): "no eligible judge seat distinct from creator 'x'
        /// (…)". Populated whether or not the floor gated the unit; `None` when a judge ran or
        /// none was wanted.
        judge_skipped_reason: Option<String>,
        /// (DES-L1 PR-1A, D-9 — core#488 / F-RC1-131) The Evaluator-role unit's OWN stated verdict,
        /// read by the fold from ITS output (des-adjudicated §4.1: the LAST `VERDICT[:=]` line
        /// decides, `PASS` is the only pass): `Some("PASS")`, `Some("FAIL")`, or whatever other
        /// token the evaluator wrote (`CONDITIONAL`, …) — every non-PASS denies under
        /// `denial.source == "evaluator_verdict"` into the escalation gate. `None` (wire `null`)
        /// when the layer did not read the unit (Creator/Neutral/Tool/engine-internal) AND when an
        /// Evaluator unit wrote no verdict line at all — that case denies too, with the contract
        /// text as `denial.reason`, so the denial is the machine-readable twin. Additive.
        evaluator_verdict: Option<String>,
        /// (core#850) What assured this decision — the run's contract (`mode`, `required`), the
        /// instruments that `ran` and the ones `skipped` (each with its reason), the `creator` /
        /// `evaluator` / `judge` seats, the `tree` and the `attempt`. Also persisted on the unit.
        /// Boxed: the receipt is the bulk of the largest variant (clippy `large_enum_variant`).
        assurance: Box<crate::assurance::AssuranceReceipt>,
    },
    /// (DES-STUDIO-COCKPIT-001 §3 B2) A unit was dispatched to a worker — emitted at EVERY dispatch
    /// (initial + each re-dispatch), so a client sees rework happen. `attempt` increments on re-dispatch;
    /// the FIRST dispatch is `attempt=0`, so `attempt>0` marks rework (a re-dispatch).
    UnitDispatched {
        session: String,
        ord: u32,
        attempt: u32,
        /// (core#468) The BASE skill directive this dispatch carries — `{name, role}`, see
        /// [`BaseSkill`]. `None` (wire `null`) when the run declares no base skill. Additive.
        base_skill: Option<BaseSkill>,
    },
    /// (DES-STUDIO-COCKPIT-001 §3 B3) Token/cost burn for one unit run, emitted after the unit completes.
    /// `cost_usd` is `Some` when the CLI reports cost directly (claude) or a price table resolves it, else
    /// `None` (tokens shown without a fabricated dollar figure). Only emitted for seats that report usage.
    CliUsage {
        session: String,
        ord: u32,
        attempt: u32,
        input_tokens: u64,
        output_tokens: u64,
        /// Of `input_tokens`, the portion served from cache (read) and spent creating cache. A
        /// breakdown OF `input_tokens`, not additional tokens; `0` when the adapter reports no split
        /// (FINDING-012).
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
        cost_usd: Option<f64>,
    },
    /// (core#412) An agent unit's seat reported NO usage for this attempt (its adapter carries no
    /// token counts — today every seat but claude on the wrapped carrier, and any ACP adapter that
    /// sends none). Emitted where [`CoreEvent::CliUsage`] would be, so a run's burn says which units
    /// are UNREPORTED instead of reading them as $0. Additive.
    CliUsageUnreported {
        session: String,
        ord: u32,
        attempt: u32,
        cli: String,
    },
    /// (DES-STUDIO-COCKPIT-001 §3 B4) The data files a unit's CLI touched (from `tool_use` file paths),
    /// emitted after the unit completes when ≥1 file was seen. Absent for seats that report no file access.
    DataUsed {
        session: String,
        ord: u32,
        files: Vec<String>,
    },
    /// (FINDING-046) The tool NAMES a unit's CLI invoked this attempt (`tool_use.name` — Read/Bash/Edit/…),
    /// emitted after the unit completes when ≥1 tool was seen. Before this, an operator watching the event
    /// stream saw a unit burn hundreds of tool calls with nothing in the log naming even one — governed AND
    /// ungoverned. Distinct from `DataUsed` (only file-touching tools show a path there; a Bash or a no-file
    /// tool contributes a NAME here but no file). Absent for seats that report no tool activity (passthrough)
    /// and for the ACP path today (its tool identity needs a separate frame parse — see `TurnResult.tools`).
    ToolInvoked {
        session: String,
        ord: u32,
        attempt: u32,
        tools: Vec<String>,
    },
    /// A live PTY worker has produced NO output for `stalled_secs` while its turn is
    /// still open — it may be sitting at an interactive prompt the sentinel parser
    /// cannot answer. Emitted once per turn; the operator can inspect via the terminal
    /// surface or inject a response.
    WorkerStalled {
        session: String,
        ord: u32,
        terminal_id: String,
        stalled_secs: u64,
    },
    /// A run is persisted `executing` but THIS process holds no worker for it — the daemon
    /// restarted mid-run and nothing recovered it. Emitted once per orphaned run at startup.
    ///
    /// Deliberately NOT `WorkerStalled`. That event means a live PTY has gone quiet, and its
    /// `terminal_id` maps to a real terminal stream a consumer can open. This case has no worker and
    /// no terminal, and the first version of it said so by sending `WorkerStalled` with an empty
    /// `terminal_id` and `stalled_secs: 0` — leaving consumers to infer the cause from a blank
    /// string. Studio's renderer took that at face value and told the operator "no output for 0s —
    /// may be waiting at an interactive prompt (open Term or inject)": an instruction to open a
    /// terminal that does not exist and inject into a worker that is not there.
    ///
    /// One event, two causes, distinguished by a sentinel value is the shape this codebase keeps
    /// paying for (FINDING-050). A separate variant makes the two answerable apart.
    RunOrphaned {
        session: String,
        ord: u32,
        /// What the operator should do about it — resume is a real, specific endpoint.
        detail: String,
    },
    /// A structured assumption parsed from a completed unit's output — currently the
    /// external-transform convention: a third-party library/service transforms a payload.
    /// `known=false` marks a needs-research placeholder a human should review.
    AssumptionRecorded {
        session: String,
        ord: u32,
        kind: String,
        library: String,
        transform: String,
        known: bool,
        detail: String,
    },
    /// A unit finished (approved + output captured).
    UnitDone { session: String, ord: u32 },
    /// A unit was denied (gate veto — never reaches approved).
    UnitDenied { session: String, ord: u32 },
    /// A worker failure halted this unit (run is transitioning to Failed). `detail` is a bounded
    /// excerpt of the worker's output; `failure_kind` names the category for UI dispatch.
    StepFailed {
        session: String,
        ord: u32,
        attempt: u32,
        detail: String,
        failure_kind: StepFailureKind,
    },
    /// The agent triage judge decided the remedy for an UNRECOGNIZED worker failure
    /// (the generalization of the static environment-refusal table): `decision` is one of
    /// `retry_with_flag` / `retry` / `escalate` / `fail`; `analysis` is the judge's
    /// bounded reasoning.
    FailureTriaged {
        session: String,
        ord: u32,
        decision: String,
        analysis: String,
    },
    /// The engine restarted while a unit was in-flight and is re-dispatching it. `attempt` is the
    /// NEW (post-bump) attempt number so the UI can show ⚠×N crash-redrive badges.
    CrashRecoveryRedrive {
        session: String,
        ord: u32,
        attempt: u32,
    },
    /// The run paused at a human-confirm gate BEFORE the unit with this `ord`. The operator must
    /// `confirm_gate` (approve / reject / cancel) to proceed. `prompt` is the gate question.
    ///
    /// `reviewing_ord` names the unit whose OUTPUT the human is being asked to judge, which is
    /// usually not `ord`. A DEF-declared gate fires *after* its phase's work, so the preceding
    /// phase demanded the pause and its output is the artifact under review; a triage, refusal, or
    /// not-pass-verdict escalation is about the failed unit's own output. `None` means nothing has
    /// been produced to review — the run-level `--confirm` policy paused before `ord` ran.
    ///
    /// Without it the log cannot answer "why did this run pause here, and on what?" — recovering
    /// that took re-reading the workflow def and re-deriving `should_pause` by hand (FINDING-032).
    /// For a system that re-derives "done" from evidence, a governance pause has to describe itself.
    AwaitingHuman {
        session: String,
        ord: u32,
        reviewing_ord: Option<u32>,
        prompt: String,
        /// WHY the run paused (review of #456, F7; additive): `run_level` (the launch's
        /// `human_confirm` policy), `def` (the preceding phase's workflow-declared gate),
        /// `deliver` (the engine's deliver gate, F-E2E-030), `terminal` (an unconditional gate on
        /// the last phase), `escalation` (a not-pass verdict under `human_confirm_if`), `failure`
        /// (a worker failure the operator may retry) or `triage` (a failure triage escalated). A
        /// consumer keys on this, never on the prompt's wording.
        gate_kind: String,
        /// (core#759 follow-up) For a `team_dispute` pause: the ids of the unresolved HIGH
        /// findings the dispute is about (the run's `team.dispute.finding_ids`, the same list
        /// `gate.opened{kind: team_dispute}` carries), so a client can name them beside the
        /// answers without reading the team stream. Empty for every other kind, and then ABSENT
        /// on the wire.
        finding_ids: Vec<String>,
        /// (core#820) For a `consent` pause: what each answer would write, from the dry-run plan
        /// the gated unit depends on — `choices` / `recommended` / `choiceLabels` / `writeTargets`
        /// (per answer token) / `writePlanOrd` / `writeTargetsSkipped`, or `writeTargetsMissing`
        /// when no plan ran. `None` for every other kind, and then ABSENT on the wire.
        consent: Option<Box<crate::consent_plan::ConsentOffer>>,
        /// (domain-graph-3) For a `repeat` pause: the loop command's decision — its choices
        /// (`choices` / `recommended` / `choiceLabels`) and its line (`repeatLine`). `None` for
        /// every other kind, and then ABSENT on the wire.
        repeat: Option<Box<crate::repeat::Signal>>,
        /// (core#1808) Which opening of a gate this is (the durable row's `gate_seq`): a client
        /// sends it back with the answer (`GateExpect::gate_seq`), and an answer for an earlier
        /// opening is refused `gate_changed` even at the same ord. `gateSeq` on the wire.
        gate_seq: u32,
    },
    /// A paused run was resumed by a human approval (optionally with an amendment applied).
    Resumed { session: String, ord: u32 },
    /// A run was cancelled (by the operator, or by a rejected gate).
    /// `tool_children_killed` is the count of tool child process groups that were signalled
    /// (SIGTERM) BEFORE the cancel was written and this event emitted (core#500 / AC2); 0 when no
    /// tool unit was live. (core#1409) The SIGKILL escalation of a group that outlives its grace
    /// runs off the actor, after this event. A kept worktree's `WorktreeRetained` follows this
    /// event, once the cancel's off-actor reap ends.
    RunCancelled {
        session: String,
        tool_children_killed: u32,
    },
    /// A run halted as `Failed` at the unit with this `ord` — a governance deny or a worker failure
    /// (the run-level deny contract: never complete past a rejection).
    SessionFailed { session: String, ord: u32 },
    /// A repository was registered into the registry.
    RepoRegistered { repo_ref: String },
    /// The session reached a terminal/awaiting state.
    SessionCompleted { session: String },
    /// A PTY worker session opened for a run (keyed per `run_id`, not per unit — one PTY
    /// session spans the whole run). The CLI process is now alive and accepting prompts.
    /// `terminal_id` matches the `TerminalOpened` id on the terminal event stream.
    WorkerSessionStarted {
        session: String,
        terminal_id: String,
        cli_key: String,
    },
    /// An ACP (Agent Client Protocol) persistent session opened for a `(run_id, cli_key)` pair.
    /// `acp_session_id` is the session identifier the ACP binary assigned during the handshake.
    AcpSessionStarted {
        session: String,
        cli_key: String,
        acp_session_id: String,
    },
    /// (core#418) The ACP session that just opened REPLACES a process the engine closed itself, so
    /// the run paid a cold start: `reason` is `posture_switch` (a fenced unit reached a
    /// write-posture process, or the reverse, F-036), `fenced_unit_quiesced` (the previous fenced
    /// unit's process died with that unit) or `turn_settled` (core#762). `ms` is the cost — from
    /// the close (posture switch) or the spawn (otherwise) to the opened session.
    AcpProcessRestarted {
        session: String,
        ord: u32,
        attempt: u32,
        cli_key: String,
        reason: String,
        ms: u64,
    },
    /// (core#762) The bridge sent no `stopReason` for `quiet_secs` after the worker's final
    /// MESSAGE, with no tool call open, so the ENGINE ended the turn and kept its output
    /// (`output_bytes`) as the attempt's result, which goes to the fold and the floor like any
    /// completed turn. A stall after a complete final message is a transport fault, not a dead
    /// worker: a watchdog seeing this does not reassign. The wedged process is never reused.
    AcpTurnSettled {
        session: String,
        ord: u32,
        attempt: u32,
        cli_key: String,
        quiet_secs: u64,
        output_bytes: usize,
    },
    /// The ACP runner fell back to single-shot wrapped-CLI execution for this unit.
    /// This event is the disclosure channel: `reason` is the human-readable warning (it is not
    /// prepended to step output, core#970); `fallback_kind` is a stable slug for UI dispatch
    /// (see acp_runner constants).
    AcpFallback {
        session: String,
        cli_key: String,
        reason: String,
        fallback_kind: String,
    },
    /// (EVT-003) A PTY-based persistent worker session is being REUSED for a subsequent unit
    /// in the same run — the session was already open and the prompt will be written into it.
    /// Fires before the prompt write. Confirms the prompt-cache sharing invariant; absence for a
    /// multi-unit run means every unit paid cold-start cost.
    WorkerSessionReused {
        session: String,
        /// The existing PTY terminal id being reused.
        terminal_id: String,
        /// The unit ord this prompt is being submitted for.
        ord: u32,
    },
    /// (EVT-004) A PTY-based persistent worker session was explicitly closed. `reason` is one of:
    /// - `"run_complete"` — normal end-of-run teardown via `on_run_complete`
    /// - `"error"` — the PTY write failed and the stale session is being dropped
    /// - `"reassigned"` — the unit was reassigned to a different CLI; the old session is closed
    ///   before the new one is opened for the re-dispatched unit
    ///
    /// Paired with `WorkerSessionStarted` and `WorkerSessionReused` to form the full session lifecycle.
    WorkerSessionClosed {
        session: String,
        /// The PTY terminal id that was closed.
        terminal_id: String,
        /// Why the session was closed: `"run_complete"`, `"error"`, or `"reassigned"`.
        reason: String,
    },
    /// (EVT-007) One or more prior unit outputs were injected into the current unit's ACP context
    /// before dispatch. Only fires when `prior_units` is non-empty; fires before `UnitExecuting` for
    /// the receiving unit.
    ///
    /// Two independent reasons put a prior in this list, and the `label` says which
    /// (`actor::prior_context_label`): the receiving unit's `depends_on` DECLARED the
    /// prior's phase, or the prior ran on a different CLI (the original multi-CLI Tutti-inspired
    /// sharing path). Before FINDING-024 only the second reason existed, so this event **never
    /// fired on a single-CLI run** — every shipped workflow's default. Its absence across the whole
    /// P3 campaign is what proved those phases executed context-free, so treat a run with declared
    /// dependencies and no EVT-007 as a regression signal, not as a quiet success.
    UnitContextInjected {
        session: String,
        /// The unit receiving the injected context.
        ord: u32,
        /// The CLI key of the receiving unit.
        recipient_cli: String,
        /// The prior units whose outputs were injected (by ord + label + byte size).
        prior_units: Vec<InjectedContext>,
    },
    /// (EVT-008) One governance hook decision replayed from the NDJSON decisions log, collected
    /// by `gate_hook::collect_hook_decisions` and emitted from `pipeline::apply_and_finish_unit`
    /// after `fold_input_denial` returns. One event per tool-call decision entry in the log.
    /// Fires at gate time (post-fold), not in real-time during execution. `tool_name` is the
    /// tool the hook intercepted (e.g. `"Bash"`, `"Edit"`); `decision` is `"allow"`,
    /// `"allow_with_conditions"`, or `"deny"`; `denying_policy` is the first policy id that
    /// denied, when `decision == "deny"`.
    GovernanceHookFired {
        session: String,
        ord: u32,
        attempt: u32,
        tool_name: String,
        decision: String,
        denying_policy: Option<String>,
        /// (TR-W2, additive) Every rule the decision fired (the claim's `policy_ids`), for EVERY
        /// decision — a fired `effect: warn` rule rides an `allow` decision here (it carries no
        /// obligations, so the fold does not make it `allow_with_conditions`).
        /// Always on the wire (`[]` when none), so a consumer can tell an engine that reports
        /// fired rules from one that predates the field.
        fired_policies: Vec<String>,
    },
    /// (EVT-009) A pinned, approved deterministic validator was successfully loaded from the vault
    /// and attached to a unit during `attach_pinned_validators`. Fires at plan time (before the
    /// unit runs). `pin` is the content-hash pin; `criterion` is the validator's human-readable
    /// acceptance criterion.
    ValidationPinAttached {
        session: String,
        ord: u32,
        pin: String,
        criterion: String,
    },
    /// (EVT-010) A unit's result was DENIED and the run was escalated to human review instead of
    /// being auto-failed. Fires alongside `AwaitingHuman` (`gate_kind: escalation`) to identify
    /// the escalation type. Until core#464 only a `HumanConfirmIf(VerdictNotPass)` def gate could
    /// open it and `condition` was always `"verdict_not_pass"`; now EVERY denial the gate fold
    /// produces opens it, and `condition` is the DENIAL CLASS a consumer keys on:
    /// `verdict_not_pass` (the output gate's policy decision, the agent judge, the evaluator
    /// second pass), `evaluator_mutated_worktree` (a read-only phase changed the tree — the
    /// worktree guard), `boundary_deny` (input governance refused a tool call), `floor_failed` (a
    /// deterministic floor — repo checks, pinned validator, substance, deliverables).
    /// `verdict_summary` is the denial reason. The additive fields carry what a decision arm needs
    /// without re-reading the unit: `attempt` (the attempt whose output — persisted as the unit's
    /// REJECTED transcript — and decisions log the gate reviews), `denial_source` (the raw layer
    /// token, `gateEvaluated.denial.source`), `def_gate` (the unit's own def declared the
    /// escalation; `false` = engine-authored), `output_captured` (the phase produced output text —
    /// the precondition of an "accept the captured output" arm), `restored` + `discarded` +
    /// `suggestion_ref` (the guard's restore outcome, mirroring `worktreeRestored`; `false` /
    /// empty / `null` for every other class).
    GateEscalated {
        session: String,
        ord: u32,
        condition: String,
        verdict_summary: String,
        /// (core#549) `true` when the evaluator's findings were trimmed to fit
        /// [`crate::validator::EVALUATOR_FINDINGS_CAP`] — every ITEM verdict rides `verdict_summary`
        /// whole, the cut lines are named in a `…` note line (core#2004), and this flag names the
        /// trim on the wire.
        verdict_summary_trimmed: bool,
        attempt: u32,
        denial_source: String,
        def_gate: bool,
        output_captured: bool,
        restored: bool,
        discarded: Vec<crate::worktree_guard::ChangedPath>,
        suggestion_ref: Option<String>,
    },
    /// (EVT-011) A unit's work was dispatched via the `PhaseExecutor::Tool` path (a direct
    /// subprocess command, bypassing the council and CLI runner entirely). Fires just before
    /// the tool command spawns. `cmd` is the full command including the binary; `workdir` is
    /// the working directory (the session workdir, or `None` if unset).
    ToolExecutorDispatched {
        session: String,
        ord: u32,
        cmd: Vec<String>,
        workdir: Option<String>,
    },
    /// (core#500 / F-BM-008) The engine KILLED a Tool executor's child — its process group on
    /// unix, the leader only on Windows — because the run's launch identity was invalidated
    /// while the command ran: `CancelRun` (an operator cancel), `ReassignUnit` (a supersede) or
    /// a daemon shutdown (best-effort; this frame never reaches the wire on that path — the
    /// actor loop has already broken). Follows `runCancelled` on a cancel and
    /// `unitReassigned` → `toolExecutorDispatched` on a supersede. `pid` is the killed leader,
    /// `ran_ms` how long it ran. `reason` is the invalidation signal the CHILD observed
    /// (`cancelled` = the run tombstone, `superseded` = the launch sequence moved, `shutdown`);
    /// an operator cancel flips the tombstone and the sequence inside `cancel_run` and the
    /// tombstone is NOT retired afterwards, so the word reads `cancelled` on a cancel path.
    /// Consumers key on ORDER (this frame after `runCancelled`), never on the string.
    ToolExecutorKilled {
        session: String,
        ord: u32,
        attempt: u32,
        pid: u32,
        reason: String,
        ran_ms: u64,
    },
    /// (EVT-016) Input governance was successfully armed for a unit — the gate-hook settings file
    /// was written, the ARMED marker was written to the decisions log, and the governed CLI
    /// invocation is about to start. `path` is `"wrapped_cli"` (the `--settings`-injection path)
    /// or `"acp"` (the ACP stdio-mode governed session path). `db_path` is the estate store the
    /// gate-hook subprocess will open read-only to evaluate tool calls.
    GovernanceContextArmed {
        session: String,
        ord: u32,
        attempt: u32,
        path: String,
        db_path: String,
    },
    /// (EVT-017) A unit that the workflow declared GOVERNED ran with input governance UNENFORCED.
    /// The wrapped carrier emits this when its CLI has no gate-hook adapter; the ACP carrier emits
    /// it when its pinned adapter has not been admitted to the shared permission gate. `reason`
    /// names the applicable carrier and missing admission, so either unchecked path is visible.
    ///
    /// This is not a fallback and nothing retries: the unit runs, and `UnitOutputCaptured` reports
    /// `governed: false`. That bare `false` is indistinguishable from an ungoverned-by-design unit,
    /// which is why this event exists — it names the CLI and the reason, so an evidence packet can
    /// tell "no governance was asked for" apart from "governance was asked for and could not be
    /// applied". Measured on `pilot-migration-001`: the `evaluator_distinct` router moved ord 4 off
    /// claude to `agy`, and that unit produced no ARMED marker, no hook firings, and no claims,
    /// while units 1–3 armed normally (FINDING-063). ACP now uses the same audit vocabulary so an
    /// unadmitted adapter cannot be mistaken for an armed carrier.
    ///
    /// The routing interaction is the sharp edge: `evaluator_distinct` exists to keep the evaluator
    /// off the creator's CLI, so on a claude-creator run it *necessarily* selects a CLI that cannot
    /// be governed. The unit whose job is to judge the work independently is the one structurally
    /// guaranteed to run unchecked.
    GovernanceUnenforced {
        session: String,
        ord: u32,
        attempt: u32,
        /// Which CLI ran unchecked — per carrier: the wrapped path emits the binary the unit
        /// was actually routed to (argv[0]); the ACP path emits the registry seat key (the
        /// identity the roster convenes by; there is no separate argv[0] on that path). Audit
        /// consumers should treat this as a display/correlation name, not parse it.
        cli: String,
        reason: String,
    },
    /// (DES-GOV-008 Boundary 1 / A1) A CLI worker spawned WITHOUT the kernel write-containment
    /// floor armed, on a run that requested it (the default-OFF `os_sandbox` capability was ON).
    /// Fires at spawn time on either carrier when the applied level is below `Sandboxed` for WRITE
    /// containment: `BestEffort` (no sandbox tool on PATH — all of Windows; a host without
    /// `sandbox-exec`/`bwrap`; or a supported tool present but the worktree root failed to
    /// canonicalize so arming was skipped), or `NetworkOnly` (`firejail` denies network only, which
    /// is not write-containment for a WORKER whose network is deliberately open anyway). This is the
    /// WRITE-containment sibling of `GovernanceUnenforced` — a unit running without the deny floor is
    /// never silent. It is NOT an exfiltration or audit claim. It does NOT fire when `os_sandbox` is
    /// OFF (the feature was not requested) or when the floor armed (`Sandboxed`). (IG1-core-2) It
    /// also fires, `level: "best-effort"`, for a GOVERNED unit on a seat of governance class
    /// `os_sandbox` whose default repository boundary did not arm (`reason` names why:
    /// `not_a_worktree`, `no_launcher`, `cannot_arm`, …), beside its `GovernanceUnenforced`.
    SandboxUnenforced {
        session: String,
        ord: u32,
        attempt: u32,
        /// Which CLI ran uncontained — same per-carrier convention as `GovernanceUnenforced`:
        /// the wrapped path emits `argv[0]`; the ACP path emits the registry seat key.
        cli: String,
        /// The level ACTUALLY applied (`best-effort` / `network-only`), lower-cased on the wire.
        level: String,
        /// Human-readable why: "no OS-sandbox tool on PATH", "firejail is network-only (no write
        /// containment for a worker)", or "…worktree root <p> failed to canonicalize; arming skipped".
        reason: String,
    },
    /// (core#396) A worker launch was handed a skills root — the immutable snapshot crew published
    /// (`WICKED_SKILLS_SNAPSHOT`), or the live installed plugin when none was published. Fires once
    /// per DISPATCH: per unit on the wrapped path (`path: "wrapped_cli"`, the `--plugin-dir` flag),
    /// per turn on the ACP path (`path: "acp"` — the spawning turn's `session/new` plugins
    /// handshake, and every later turn of the cached session — a later unit, a rework or retry
    /// attempt — reporting the generation that session was opened with, under the turn's own
    /// `ord`/`attempt`; core#743), and once per TOOL-COMMAND unit of a run that names skills
    /// (`path: "tool_cmd"`, `cli: "tool"` — the plan-wide admission before the command runs; no
    /// process is handed the root, but the run was judged against this generation, so the
    /// session pins it from its first unit). This is the record crew consults before reaping a
    /// snapshot generation: a `gen` still named by a live session is in use.
    /// `gen`/`content_hash` are `snapshot.json`'s for a published snapshot and `None` for the
    /// installed-plugin fallback (`source: "live-cache"`), which has nothing to reap.
    SkillsSnapshotHanded {
        session: String,
        ord: u32,
        attempt: u32,
        /// The carrier: `"wrapped_cli"` or `"acp"` — the same vocabulary as `GovernanceContextArmed`.
        path: String,
        /// The seat it was handed to (the wrapped path's CLI key / the ACP registry seat key).
        cli: String,
        gen: Option<String>,
        content_hash: Option<String>,
        /// The plugin root the worker was pointed at — the concrete generation directory.
        root: String,
        /// `"published"` (a crew snapshot) or `"live-cache"` (the installed plugin fallback).
        source: String,
        /// The lever the skills rode (`claude_plugin` | `codex_skills_dir` | `pi_skill_flags` |
        /// `opencode_config` | `copilot_add_dir`; `launcher_only` for a seat handed the launcher
        /// and no skills, with an empty `skills` (not reported today: such a launch emits no
        /// handoff); `none` for a tool-command unit's admission).
        lever: String,
        /// The frontmatter names that lever delivered to this seat (skill usage: what was handed
        /// and can be judged unused). Empty for `none`.
        skills: Vec<String>,
    },
    /// (F-036) An `executes_code: false` phase — an evaluator, a recon rung, a review — CHANGED
    /// the worktree it was working in. Emitted at the gate fold when the engine's own before/after
    /// tree snapshots differ (`worktree_guard`), for EVERY seat and carrier, independent of the
    /// CLI's governance adapter. `changed` names EVERY differing path — each one denies (source
    /// `worktree_guard` on the same unit's `gateEvaluated.denial`); there are no exemptions.
    /// `headMoved` means the run branch was committed/amended/reset, which denies on its own.
    EvaluatorMutatedWorktree {
        session: String,
        ord: u32,
        attempt: u32,
        /// The seat that ran the unit (`assigned_cli`; empty when unassigned).
        cli: String,
        /// The workflow phase id (`verify`, `adversarial-review`, …); empty for a unit with no
        /// phase suffix.
        phase: String,
        before_tree: String,
        after_tree: String,
        head_moved: bool,
        changed: Vec<crate::worktree_guard::ChangedPath>,
        /// (F-3R2-010, core#431) Whether the engine RESTORED the creator's tree (`before_tree`)
        /// in the worktree right after detecting the mutation — so the retry a human approves
        /// runs against the verified tree, never against the evaluator's edit. When `true`, a
        /// `worktreeRestored` event follows with the discarded paths. `false` means the restore
        /// failed or was not attempted (`restore_error` says why) and the operator-facing denial
        /// keeps the manual `git read-tree` remedy.
        restored: bool,
        restore_error: Option<String>,
    },
    /// (F-3R2-010, core#431) The engine put the creator's tree back after an `executes_code:
    /// false` phase changed it (`evaluatorMutatedWorktree` with `restored: true`): the run
    /// branch's `HEAD` is back at the baseline commit when the phase had moved it, the index and
    /// working tree match `tree` (the baseline the actor snapshotted at dispatch), and every path
    /// the phase ADDED is deleted. `discarded` names exactly what the evaluator's edit was —
    /// the same list the mutation event carried — so the ledger shows what was thrown away.
    /// Emitted at the gate fold, before `gateEvaluated`; the gate's `denialReason` states the
    /// restore, and the `awaitingHuman` prompt that follows says the retry runs against the
    /// restored tree.
    WorktreeRestored {
        session: String,
        ord: u32,
        attempt: u32,
        cli: String,
        phase: String,
        /// The tree id the worktree was restored to (the creator's baseline).
        tree: String,
        /// The commit `HEAD` was reset to when the phase had moved it; `None` when it had not.
        head: Option<String>,
        discarded: Vec<crate::worktree_guard::ChangedPath>,
        /// (F-433-008) Where the discarded tree was pinned (`refs/wicked/suggestions/<run>/<ord>/
        /// <attempt>`, a commit whose tree is the evaluator's `afterTree`) — `null` when the pin
        /// failed. The #432 suggestion lane reads the edit back from here.
        suggestion_ref: Option<String>,
    },
    /// (F-3R2-013, core#431) Before the run's `deliver` tool phase pushed, the engine LIFTED the
    /// run's work onto the remote default branch's CURRENT tip and said what that did. `outcome`
    /// is one of: `unchanged` (the base was already the remote tip — the deliver rebase is a
    /// no-op and the tree the checks verified is the tree that ships), `lifted` (the remote
    /// moved; the run's changes were re-applied onto its tip in the worktree, `tree_before` →
    /// `tree_after`, and the repository's own checks were RE-RUN on the lifted tree — see the
    /// `repoChecksEvaluated` for this unit — before the push was allowed), `conflict` (the lift
    /// would conflict in `conflicts`; the worktree was left exactly as verified and the deliver
    /// unit FAILED with a `LIFT-CONFLICT` remedy — nothing was rebased or pushed), `skipped`
    /// (the lift could not be DECIDED — no remote / fetch failed / git too old / a history the
    /// engine does not lift; the worktree was never touched and the deliver script's own rebase
    /// then stands, as before), or `failed` (the lift was decided but its APPLICATION failed
    /// part-way — the worktree may hold a partial state, the deliver unit fails closed, nothing
    /// was pushed). The deliver gate never pushes a tree that was not verified.
    DeliverLiftEvaluated {
        session: String,
        ord: u32,
        attempt: u32,
        outcome: String,
        /// The remote default ref the lift targets (`origin/main`), when one was resolved.
        base_ref: Option<String>,
        /// The run branch's `HEAD` before the lift (the base the work was verified on).
        base_before: Option<String>,
        /// The remote tip the work now sits on (`lifted`) or would have (`conflict`).
        base_after: Option<String>,
        tree_before: Option<String>,
        tree_after: Option<String>,
        conflicts: Vec<String>,
        note: Option<String>,
        /// (core#850) The DELIVERY's receipt: the run's contract, what this lift re-verified
        /// (`repo_checks` when the lifted tree was re-checked), every instrument any gate of the run
        /// skipped (aggregated from the units' receipts), the tree delivered and the attempt.
        assurance: crate::assurance::AssuranceReceipt,
    },
    /// (F-3R2-009, core#431; F-4R2-004) A FENCED unit asked to run a WRITE-CLASS tool
    /// (edit/write/delete/move, by ACP `kind` or by tool name) and the engine REFUSED the call at
    /// the carrier's permission boundary. Two postures fence (`posture`): `read-only` — an
    /// `executes_code: false` evaluator or recon rung, refused every write; `deliverable-roots`
    /// — a BOUND creator whose phase declared `executes_code: false`, allowed to write inside the
    /// run's declared `extra_write_roots` and refused into the tree under review or anywhere
    /// else. `role` names the unit's actual role: the TYPE NAME is historical (it predates the
    /// creator posture) and a consumer must read `role`, not the name, to know who was refused —
    /// before F-4R2-004 crew's interactive `revise` creator was refused its own deliverable and
    /// logged as a "read-only evaluator". Fires on the ACP carrier (`carrier: "acp"`) for a seat
    /// whose adapter is ADMITTED to input governance — the admission proof is that the adapter
    /// blocks on `session/request_permission` per tool call. A read-only unit on an UNADMITTED
    /// ACP seat (pi-acp, codex-acp) never starts an ACP turn: it is routed to the wrapped carrier
    /// (`acpFallback` with `fallbackKind: "read_only_requires_wrapped"`), where the read-only
    /// lever is an argv fact (`--sandbox read-only` / `--exclude-tools edit,write`) and no
    /// per-call event exists — consumers must not wait for this event on that route. A refused
    /// call costs the seat one tool call, not the phase a retry; the worktree guard remains the
    /// backstop for what a permission boundary cannot see (a `bash` heredoc).
    EvaluatorToolCallDenied {
        session: String,
        ord: u32,
        attempt: u32,
        /// The registry seat key (ACP-path convention, as `governanceUnenforced`).
        cli: String,
        carrier: String,
        tool: String,
        /// The ACP `toolCall.kind` when the agent sent one (`edit`, `delete`, `move`, …).
        kind: Option<String>,
        /// The path the call targeted, when its arguments carried one.
        path: Option<String>,
        /// The unit's role — `creator` | `evaluator` | `neutral` (F-4R2-004).
        role: String,
        /// The posture that refused — `read-only` | `deliverable-roots` (F-4R2-004).
        posture: String,
        reason: String,
    },
    /// (F-7R2-012, wave 6) A worker seat asked to run a REMOTE-WRITING command — `git push`,
    /// `gh pr create|merge|edit|comment`, a `gh api` mutation, `gh release`, … — and the engine
    /// REFUSED it: delivery is performed by the run's deliver phase (which lifts, re-verifies,
    /// pushes and opens the PR so the ledger records it), never by a creator or evaluator seat.
    /// Emitted on both carriers: the ACP permission bridge (`carrier: "acp"`) answers the seat's
    /// `session/request_permission` with its reject option; the wrapped carrier's `PreToolUse`
    /// gate hook (`carrier: "wrapped_cli"`) blocks the call and the fold replays the record at the
    /// gate. `role` names the unit's role (`creator` | `evaluator` | `neutral`); `command` is the
    /// command text the seat sent; `remedy` is what the seat was told to do instead. A refusal
    /// costs the seat one tool call, never the unit — the seat continues with the remedy.
    WorkerToolCallDenied {
        session: String,
        ord: u32,
        attempt: u32,
        /// The registry seat key.
        cli: String,
        carrier: String,
        role: String,
        /// The tool the seat invoked (`Bash`, `bash`, `shell`, …).
        tool: String,
        command: String,
        reason: String,
        remedy: String,
    },
    /// (wicked-core#1566; additive) No git identity resolves in the run's worktree, so a seat's
    /// commits there are refused (wicked-core#1485): which roles are missing (`author`,
    /// `committer`) and what to run. Emitted once, when the worktree is ready.
    GitIdentityMissing {
        session: String,
        roles: Vec<String>,
        remedy: String,
    },
    /// (F-E2E-029 review F4; additive) The WRITE CONTAINMENT the seat assigned to an agent unit
    /// actually runs under, disclosed at distribution so an operator is never left believing a
    /// fence is hermetic: `os` — (core#993) the unit runs on the container seat floor
    /// (`WICKED_SEAT_FLOOR=container`; a governed or engine-internal unit) in its own seat
    /// container, the reason naming it; or (IG1-core-3) the seat sits on the OS-sandbox floor
    /// (governance class `os_sandbox`, or `acp.os_sandbox: true`) AND the run is bound to a linked
    /// worktree AND this host's launcher arms (codex: its own sandbox); `advisory` — any of the
    /// three failed, and
    /// `reason` names which (not on the floor; `not_a_worktree`; `no_launcher` / `cannot_arm`), so
    /// containment is the worktree guard plus the command-text fences (remote-write, install),
    /// which a shell can evade. A prediction at distribution: the arm site's marker is the fact. Run `01234444`'s creator ran `advisory` and put 194 MB
    /// of `node_modules` into the customer's clone root; nothing had said so.
    SandboxPosture {
        session: String,
        ord: u32,
        /// The registry seat key.
        cli: String,
        /// `os` | `advisory`.
        posture: String,
        reason: String,
    },
    /// (F-E2E-028 review F6; additive) A terminal run's worktree was KEPT because it holds
    /// uncommitted work the run branch does not carry — named on the wire, not only on stderr,
    /// so a skin can point the operator at the path. Cancel and the terminal reap apply the same
    /// rule; the retention window (`WICKED_COMPLETED_WORKTREE_KEEP_DAYS`) then reaps it clean-only.
    WorktreeRetained {
        session: String,
        /// The kept worktree's absolute path.
        path: String,
        reason: String,
    },
    /// (QE acceptance, operator ruling 2026-10-10) The run's QE acceptance decision changed at a
    /// unit's dispatch: the run's QE unit scored its diff (`basis: "diff"`, `required` or
    /// `waived` with the score and its reasons), or a creator dispatched after a waiver revoked it.
    /// The decision is on the session's contract (`assurance.qe`) from this point on.
    QeAcceptanceDecided {
        session: String,
        ord: u32,
        qe: Box<crate::assurance::QeAcceptance>,
    },
    /// (F-3R2-013, core#431) How the run's BASE commit was chosen when its worktree was minted:
    /// the engine fetches `origin` and, when the registered clone's `HEAD` is behind the remote
    /// default branch's tip (a fast-forward), bases the run on that tip — so the worker starts
    /// from the current code and the deliver lift has nothing to move. `lifted: true` means the
    /// base moved off the clone's `HEAD` by `behind` commits; `false` means `HEAD` was already
    /// the tip, or was ahead of/diverged from it (local unpushed work — kept, and `note` says
    /// so), or no remote default ref could be resolved (`base_ref: None`). Emitted once per
    /// freshly minted worktree; a resumed run reuses its live worktree and emits nothing.
    RunBaseResolved {
        session: String,
        base_ref: Option<String>,
        base_commit: String,
        local_head: String,
        behind: u32,
        fetched: bool,
        lifted: bool,
        note: Option<String>,
        /// (F-7R2-013, wave 6) The run branch the worktree was minted on (`wicked/<run id>`),
        /// recorded with `base_commit` on the session (`run_branch` / `base_commit`) so the
        /// run's diff is servable from the branch when the worktree is gone. Additive.
        run_branch: String,
    },
    /// (F-039) The engine ran the repository's OWN checks in the run's worktree for the def's
    /// code-verifying unit (`verified_evidence` with an `executes_code` Creator upstream) — and,
    /// since core#467, for the def's `executes_code` Creator unit at the end of its own phase —
    /// and folded them into the gate as a deterministic floor. One event per fold, emitted just
    /// before `gateEvaluated` (whose `hasDeterministicFloor`/`criterion` include this floor).
    /// `checks` is what actually ran, in order, with exit code, duration, stdout/stderr TAILS,
    /// the bound it ran under and its classification; `skipped` names detected checks not run
    /// because an earlier one denied. `passed: false` ⇒ the unit is denied (source `repo_checks`,
    /// or `repo_checks_timeout` when a check hit its bound — core#469). An empty `checks` with
    /// `passed: true` means no checks were detected (no package.json typecheck/lint/test script,
    /// no Cargo.toml) — disclosed as such.
    RepoChecksEvaluated {
        session: String,
        ord: u32,
        attempt: u32,
        passed: bool,
        criterion: String,
        checks: Vec<crate::repo_checks::CheckRun>,
        skipped: Vec<String>,
        /// (wave 6, review FL-1) The OS write boundary the checks ran under (`sandboxed` |
        /// `best_effort` | …, `RepoChecksReport::sandbox_level`) — so a `passed: false,
        /// checks: []` frame says WHY on the wire.
        sandbox_level: String,
        /// `Some` when the floor REFUSED to run because no OS write boundary could be armed —
        /// the cause the studio must show beside an empty `checks` (never "checks failed").
        sandbox_error: Option<String>,
        /// `Some` when check DETECTION itself failed (an unreadable manifest) — distinct from
        /// "no checks detected".
        detect_error: Option<String>,
        /// (core#469, additive) `passed` | `failed` | `timed_out` | `not_run` — a floor that did
        /// not FINISH is never rendered as "checks failed".
        outcome: String,
        /// (core#467, additive) `creator` | `verify` — whose floor this was.
        floor: String,
        /// (core#467, additive) A creator transcript's "pre-existing" claim judged against the
        /// baseline diff (`claim_rejected` when the run base is green); `None` when no claim was
        /// made or the floor was green.
        claim: Option<crate::repo_checks::ClaimCheck>,
        /// (F-RC2-009, additive) The environment the checks ran under — read it beside a
        /// `floor_env_mismatch` check. `None` when the checks did not run.
        env: Option<crate::repo_checks::FloorEnv>,
        /// (TR-W1b, additive) On a CREATOR floor: the paths the unit changed — its dispatch
        /// baseline tree against the tree the checks ran on, through the pinned git dir — capped
        /// at [`crate::worktree_guard::CHANGED_PATHS_CAP`]. Empty (absent on the wire) when the
        /// tree did not change, on a verify floor, or when the diff could not be taken.
        changed: Vec<crate::worktree_guard::ChangedPath>,
        /// (TR-W1b, additive) `true` when `changed` was cut at the cap.
        changed_truncated: bool,
        /// (core#1144/crew#1180, additive) On a VERIFY floor: the checks it took from the creator
        /// floor of the same tree and base instead of running them, the ones it ran fresh, and
        /// why the reuse was set aside when it was (`RepoChecksReport::reused_from`). `None`
        /// (absent on the wire) when it reused nothing.
        reused_from: Option<crate::repo_checks::FloorReuse>,
        /// (DES-FLOOR-CONTAINER, additive) Which floor ran the checks: a fresh Linux container
        /// (`runner: "container"`, with its image, memory cap, caches and platform scope) or the
        /// host's OS sandbox (`macos-sandbox` | `linux-bwrap` | `none`), with `fallbackReason`
        /// when the container floor was wanted and did not run. Wire `floorRunner` (`floor` is
        /// already the stage). `None` (absent on the wire) on a report from before it existed.
        floor_runner: Option<Box<crate::checks_container::FloorRunner>>,
    },
    /// An operator retry re-ran a unit's floor on the SAME tree its last floor judged — the one
    /// exception to core#544's carry-forward (`RepoChecksReport::recheck`). Emitted right after
    /// the fresh `repoChecksEvaluated` it explains, so the gate history holds both results: the
    /// earlier frame (`previousOutcome`) and the re-run (`outcome` / `passed`), which replaces it on
    /// the unit and alone decides the gate (deny-dominant like any floor). `reason` is
    /// `operator retry`. Additive: a new frame, no existing shape changes.
    FloorRecheck {
        session: String,
        ord: u32,
        /// The attempt whose fold ran the re-run.
        attempt: u32,
        /// Why the floor re-ran on an unchanged tree (`operator retry`).
        reason: String,
        /// The tree both results were taken on (`RepoChecksReport::tree`).
        tree: Option<String>,
        /// The replaced result's `outcome` (`failed` | `timed_out` | `not_run` | `passed`).
        previous_outcome: String,
        /// The re-run's `outcome`.
        outcome: String,
        /// The re-run's `passed`.
        passed: bool,
    },
    /// (J4) A unit's floor RESUMED one a daemon restart interrupted (`RepoChecksReport::resumed`):
    /// the checks that had finished there on the same tree, base and check set were reused and
    /// only the rest ran — or the interrupted floor could not be resumed (`restarted` says why) and
    /// the checks ran from the first one. Emitted right after the `repoChecksEvaluated` it
    /// explains. Additive: a new frame, no existing shape changes.
    FloorResumed {
        session: String,
        ord: u32,
        /// The attempt whose floor resumed.
        attempt: u32,
        /// The attempt whose floor the restart interrupted.
        from_attempt: u32,
        /// The tree both floors ran on (`RepoChecksReport::tree`).
        tree: Option<String>,
        /// The checks reused from the interrupted floor, in run order.
        reused: Vec<String>,
        /// Why nothing could be reused, when the floor restarted from its first check.
        restarted: Option<String>,
    },
    /// (core#1444) The operator re-armed a unit's judge (`Rejudge` or `RecheckRules`).
    /// The next attempt (`attempt`) does not run the seat; it hands the output captured on
    /// `fromAttempt` to the judge again, drawn by the engine's own selection (`seats`: the
    /// eligible judge seats when it was armed, rotation order), on the tree as it stands.
    /// Emitted before `resumed`; the attempt's `gateEvaluated` says
    /// what the judge ruled, and a denial there escalates again.
    /// (core#1444) Also records skips carried by `RecheckRules`; empty when none were given.
    JudgeRerunRequested {
        session: String,
        ord: u32,
        /// The attempt that re-runs the judge.
        attempt: u32,
        /// The attempt whose captured output the judge reads.
        from_attempt: u32,
        /// The judge seats eligible when it was armed.
        seats: Vec<String>,
        skips: Vec<RerunSkip>,
        /// Why the last judge could not rule (the gate's denial reason).
        previous_reason: String,
        /// Who asked for it, as the gate API recorded them (`operator` when unnamed).
        by: String,
    },
    /// (EVT-001) A structured workflow def was selected for this session — the authoritative
    /// decomposition signal. Fires once per session, after `SessionStarted` and before the first
    /// `UnitPlanned`. Only emitted when a `--workflow` id was resolved (not for free-text runs).
    /// `unit_count` is the number of phases the def decomposed into.
    WorkflowSelected {
        session: String,
        workflow_id: String,
        unit_count: u32,
    },
    /// (EVT-012) A human approved a gate AND supplied an amendment text that was injected into
    /// the unit's description before re-dispatch. Fires after the amendment is persisted to the
    /// store, before `Resumed`. Only emitted when the amendment text is non-empty. This is the
    /// authoritative record for the human-in-the-loop paper trail: `Resumed` alone carries no
    /// amendment text.
    UnitReworkAmended {
        session: String,
        ord: u32,
        /// The raw amendment text supplied by the operator — for `request_changes`, the rejected
        /// review's findings followed by the operator's note.
        amendment: String,
        /// The unit's description after the amendment was injected.
        updated_description: String,
        /// (DES-L1 PR-1B) WHICH arm landed it: `cursor` (an approve's amendment on the cursor unit,
        /// today's shape), `creator` (`amendScope: creator` — routed to the first creator phase at
        /// or after the cursor), `request_changes` (the rewound creator; `ord` is that creator).
        /// Additive.
        scope: String,
    },
    /// (domain-graph-3) A Tool step that decides a loop ([`crate::repeat`]) sent the run back for
    /// another pass: every unit from `from_ord` through `ord` was re-armed at a fresh attempt and
    /// the run goes on from `from_ord`. `pass` counts the passes this loop has finished (1 after
    /// the first); `line` is the command's own progress sentence (may be empty). Fires after the
    /// units are durable and before the first of them is dispatched again.
    StepRepeated {
        session: String,
        ord: u32,
        from_ord: u32,
        pass: u32,
        line: String,
    },
    /// (core#555) A human APPROVED A GATE AND AMENDED THE RUN'S INTENT: the amendment was
    /// appended to every unit at or after `ord`, so the acceptance list each LATER EVALUATOR is
    /// handed changed with the decision. Fires after the units and the session are durable and
    /// before `Resumed`. This is the amendment's AUDIT RECORD: `unitReworkAmended` says one
    /// unit's instruction changed; this says the run's acceptance list did.
    IntentAmended {
        session: String,
        /// The gate's cursor unit — the first unit the amendment reaches.
        ord: u32,
        /// The human's own words: what the run's acceptance list now says.
        amendment: String,
        /// When it was decided (unix millis).
        at: i64,
    },
    /// (EVT-013) A worker's `ApplyStepResult` arrived and the output is ready to be gated. Fires
    /// after all terminal/idempotency/attempt guards pass, before the gate runs. `output_bytes` is
    /// the byte length of the worker's output — lets an operator immediately distinguish "0 bytes"
    /// from "8 MB that was truncated by MAX_OUT". `step_status` is `"ok"`, `"failed"`,
    /// `"cancelled"`, `"elicitation_failed"`, or `"timed_out"` — the last two kept apart from
    /// `"cancelled"` on purpose: `"timed_out"` is the engine's own turn ceiling
    /// (WICKED_UNIT_TIMEOUT_SECS), and it is the wire-visible signal that separates a
    /// turn-timeout from an operator cancel (616c8661). `governed` reflects whether the runner
    /// armed input governance for this unit.
    UnitOutputCaptured {
        session: String,
        ord: u32,
        attempt: u32,
        output_bytes: usize,
        step_status: String,
        governed: bool,
    },
    /// An operator message was delivered — written into a live PTY worker, or (ACP runs)
    /// appended to a unit's prompt at dispatch after having been queued.
    WorkerMessageInjected {
        session: String,
        message: String,
        /// `"all"` or the cli_key that was targeted.
        target: String,
    },
    /// (program context-block-core) A person's context block was accepted for the run
    /// (`set_run_context`): the version now in force, the section ids it carries (in order) and
    /// its length in characters. Never the text.
    RunContextSet {
        session: String,
        version: u64,
        sections: Vec<String>,
        chars: usize,
    },
    /// (program context-block-core) The prompt built for one seat carried the run's context block:
    /// the unit it serves (`0` for a team member turn, which serves the team), the block version it
    /// carried, the seat, and which seat it is (`unit` | `judge` | `triage` | `council` |
    /// `team_member` | `qe` | `team_review` | `send_back`; a council names each seat drawn). A
    /// launch refused after its prompt was built never ran. Never the text.
    RunContextDelivered {
        session: String,
        ord: u32,
        version: u64,
        recipient_cli: String,
        recipient: String,
    },
    /// (program DES-POWER-MODE) The intake QE plan sized the run's rigor (`wicked.run.intake.planned`).
    PowerIntakePlanned {
        session: String,
        /// The scope (intake) step's ord.
        ord: u32,
        plan: Box<crate::power::RigorPlan>,
    },
    /// (program DES-POWER-MODE) A power run was re-scored, raised, lowered or toggled: one
    /// rigor-history row (`wicked.run.rigor.rescored`), also when nothing changed.
    RigorRescored {
        session: String,
        change: Box<crate::power::RigorChange>,
    },
    /// (program DES-POWER-MODE) An orchestrator checkpoint ran (`wicked.run.checkpoint.reached`).
    PowerCheckpointReached {
        session: String,
        ord: u32,
        checkpoint: u32,
        turn: u32,
        /// `commit` | `turn` | `timer` | `pre_handoff`.
        trigger: String,
        head: Option<String>,
        /// Operator messages the next turn carries.
        picked: u32,
        rigor: String,
        paused: bool,
        /// The pause this checkpoint opened, if any.
        pause: Option<Box<crate::power::PowerPause>>,
        at: i64,
    },
    /// (program DES-POWER-MODE) An orchestrator turn started (`wicked.run.turn.started`).
    PowerTurnStarted {
        session: String,
        ord: u32,
        attempt: u32,
        turn: u32,
        cli: String,
    },
    /// (program DES-POWER-MODE) An orchestrator turn ended (`wicked.run.turn.completed`):
    /// `checkpoint` | `handoff` | `paused` | `failed` | `cap`.
    PowerTurnCompleted {
        session: String,
        ord: u32,
        attempt: u32,
        turn: u32,
        cli: String,
        outcome: String,
        summary: Option<String>,
    },
    /// (program DES-POWER-MODE) What the orchestrator did in the worktree, read off git by the
    /// engine (`wicked.run.activity.recorded`): `edit` (a file's +/- against the run base changed
    /// since the last look) or `commit` (a new commit: short sha, subject, +/-). Polled, not live.
    /// (program DES-POWER-MODE) New working notes from the power orchestrator's stream: its
    /// approach (`Some` when it was stated or restated) and the decisions it recorded, with why.
    /// Crew writes them into the run's working document as an agent-authored version
    /// (`agent:<seat>`); they never steer.
    PowerWorkingNotes {
        session: String,
        ord: u32,
        attempt: u32,
        turn: u32,
        seat: String,
        at: i64,
        approach: Option<String>,
        decisions: Vec<(String, Option<String>)>,
    },
    /// The executor returned and its isolated QE review is starting. The unit attempt remains
    /// active until review and the rest of the fold finish.
    UnitReviewStarted {
        session: String,
        ord: u32,
        attempt: u32,
        reviewer: String,
    },
    /// A seat's tool call started or finished, live from its stream (operator ask 2026-10-30; the
    /// shape power-mode-ui renders). `state` is `started` | `finished`; `kind` is `read` | `search`
    /// | `run` | `test` | `edit` | `write` | `skill` | `task` | `other`; `target` is a
    /// repo-relative path or a redacted command (<= 160 chars). See [`crate::tool_activity`].
    ///
    /// `cli` is the seat key of the launch whose stream it came from (`claude`, `codex`, `pi`,
    /// `opencode#2`, …), the same key [`CoreEvent::SkillUsed`] carries for that launch (core#1786:
    /// a QE step's executor and its reviewer seat share one `ord`, so the seat files a row, not the
    /// ord). Wire: always a non-empty string, never `null`; a frame from a core before this field
    /// has no `cli` key at all, which a reader takes as "seat unknown" (file by `ord`, as before).
    ToolActivity {
        session: String,
        ord: u32,
        attempt: u32,
        cli: String,
        at: i64,
        id: String,
        state: String,
        kind: String,
        tool: String,
        target: Option<String>,
        ok: Option<bool>,
        duration_ms: Option<u64>,
    },
    /// A skill a seat was DIRECTED to, OPENED, BROWSED or whose script it RAN, one per (attempt,
    /// signal, skill or script) (operator ask 2026-11-08: which skills are used, so the unused can
    /// be turned off). `signal` is `directed` | `opened` | `browsed` | `ran`; `skill` is the
    /// frontmatter name (`None` only on `ran`, which crew attributes through the generation's
    /// index); `via` (`phase` | `base` | `qe`) only on `directed`; `how` (`skill_tool` | `read` |
    /// `shell`) only on `opened`; `script` (snapshot-relative `scripts/<rel>`) only on `ran`. Names
    /// only: never a host path, an argument or content. See [`crate::skill_use`].
    SkillUsed {
        session: String,
        ord: u32,
        attempt: u32,
        cli: String,
        signal: String,
        skill: Option<String>,
        via: Option<String>,
        how: Option<String>,
        script: Option<String>,
        gen: Option<String>,
        source: String,
    },
    /// A seat's running token total for one unit attempt, live from its stream while it works
    /// (operator 2026-10-30: a live token and cost meter on a working chat turn or step). Claude's
    /// `stream-json` assistant messages, pi's `message_end` and codex's `turn.completed` each carry
    /// usage; the frame is the attempt's TOTAL so far (fresh + cache input, as [`CoreEvent::CliUsage`]
    /// counts it), sent when it changed, at most one per [`crate::tool_activity::USAGE_EVERY_MS`].
    /// `cost_usd` only where the seat's stream states one (pi), else `None`: the unit's
    /// `CliUsage` at its end stays the record. The total is the ATTEMPT's (a power build's turns
    /// add up) and the main loop's only (a claude subagent's messages are left out, as its
    /// `result.usage` leaves them out). Claude fills a message's `output_tokens` at its start, so
    /// its live output count is a lower bound until `CliUsage` lands. See [`crate::tool_activity`].
    UsageProgress {
        session: String,
        ord: u32,
        attempt: u32,
        at: i64,
        input_tokens: u64,
        output_tokens: u64,
        cost_usd: Option<f64>,
    },
    PowerActivity {
        session: String,
        ord: u32,
        turn: u32,
        at: i64,
        /// `edit` | `commit`.
        kind: String,
        path: Option<String>,
        added: Option<u32>,
        removed: Option<u32>,
        sha: Option<String>,
        subject: Option<String>,
    },
    /// (program DES-POWER-MODE) A hand-off step changed (`wicked.run.handoff.stepped`).
    PowerHandoffStepped {
        session: String,
        round: u32,
        max_rounds: u32,
        step: Box<crate::power::HandoffStep>,
    },
    /// (program DES-POWER-MODE) The power switch flipped (`wicked.run.power.toggled`).
    PowerToggled {
        session: String,
        toggle: Box<crate::power::PowerToggle>,
    },
    /// An operator message had no live PTY to write to (ACP-backed run) and was QUEUED —
    /// it rides the next matching unit's prompt as an operator context block.
    WorkerMessageQueued {
        session: String,
        message: String,
        /// `"all"` or the cli_key that was targeted.
        target: String,
    },
    /// A unit was stopped and re-dispatched to a different CLI (or re-routed via council).
    UnitReassigned {
        session: String,
        ord: u32,
        attempt: u32,
        previous_cli: String,
        /// `None` means the council was re-convened and its choice is the new assignment.
        new_cli: Option<String>,
        /// `true` when the previous attempt's tool child process group was synchronously killed
        /// BEFORE this event was emitted (core#500 / AC2); `false` for non-tool units or when
        /// no child was registered (e.g. the previous attempt had not yet spawned its child).
        previous_attempt_reaped: bool,
        /// (core#591) The evaluator ≠ creator fallback the NEW seat takes, as on
        /// `unitDistributed`: `Some("same_cli_instance")` when it is another INSTANCE of the CLI
        /// that created the work this unit depends on (context separated, model not),
        /// `Some("creator_seat")` when it is that very seat, `None` otherwise (and for a re-route,
        /// `new_cli: None`). Wire `distinctnessFallback`, `null` when none.
        distinctness_fallback: Option<String>,
        /// (core#2053) The attempt of the worker this reassign superseded: the attempt the running
        /// worker carries, the one before `attempt`. That worker is cancelled but not waited for,
        /// and may still write to the worktree until a [`CoreEvent::SupersededWorkerExited`] with
        /// this `ord` and attempt says it is gone. `None` when no worker was out on the unit: a
        /// unit re-seated at a gate (core#773) or before it ran (a benched seat), or a reassign
        /// while the unit was not yet running (a dispatch probe, a re-route still choosing). Wire
        /// `supersededAttempt`, `null` when none.
        superseded_attempt: Option<u32>,
    },
    /// (core#2053) A worker superseded by a reassign ([`CoreEvent::UnitReassigned`] with
    /// `superseded_attempt`) is gone: its result reached the engine, which a worker posts only
    /// after its run returned (its seat child reaped with its process group, a pod's write-back
    /// done or skipped). After this frame nothing that worker ran writes to the worktree, except
    /// what its reap does not reach: a descendant that left the seat's process group (`setsid`),
    /// a grandchild on a Windows host (no process groups), a process the kernel could not end
    /// within the reap's bound (an uninterruptible call it finishes), and the PTY session
    /// carrier's terminal, which outlives a turn. Emitted once per reassign, when the result of
    /// the last worker out on that unit and attempt arrives (two workers can share one: a previous
    /// life's, after a relaunch), before the result is dropped as stale, so it can come after the
    /// run's terminal frame. Never emitted for a worker that does not return, nor for one
    /// superseded before a daemon restart: a reader waiting for it reads those as not known gone.
    SupersededWorkerExited {
        session: String,
        ord: u32,
        /// The superseded attempt (`unitReassigned.supersededAttempt`).
        attempt: u32,
    },
    /// A seat was BENCHED for this run by what it said while doing the run's work: a worker or a
    /// judge refused on a classified dead-seat cause (`not_logged_in`, `quota_exhausted`,
    /// `not_installed`, `approval_unavailable`). Emitted once per seat, when the bench is added to
    /// `session.benched_seats`; the launcher's own bench (`source: "launcher"`) is never re-emitted
    /// here because the launcher already knows it.
    ///
    /// Before core#590 S5 the per-phase ballots told the launcher which seats were dead before any
    /// unit was routed (`councilSeatFailed`). With the ballots gone, a seat that looks signed in but
    /// cannot work (out of quota, say) is found only when its first unit fails, and nothing on the
    /// wire said so. This event is that signal, so a launcher can keep the seat out of the next
    /// launch for a while instead of handing it work again.
    SeatBenched {
        session: String,
        /// The unit whose worker or judge refused.
        ord: u32,
        /// The roster key of the benched seat.
        cli: String,
        /// The bench reason as persisted (`quota_exhausted (no success in the run)`).
        reason: String,
        /// Who benched it: `worker`, `judge`, `silence` (the launcher found it silent; only a person
        /// brings it back), or (PRODUCT-WORKS J4) `reprobe` — a seat whose quota
        /// or sign-in bench fell due did not answer its re-probe and is benched again, for longer.
        source: String,
        /// (PRODUCT-WORKS J4, core#1479) When a QUOTA or SIGN-IN bench falls due for a re-probe
        /// (unix millis): for quota, the provider's reset time when the refusal stated one, else
        /// the backoff (15, 30, then 60 minutes); for sign-in, 5, 10, then 15 minutes. `null` for a
        /// bench that never lifts by itself (a missing binary, a forced approval policy).
        /// Wire `benchedUntilMs`.
        benched_until_ms: Option<i64>,
    },
    /// (PRODUCT-WORKS J4, core#1479) A seat's quota or sign-in bench fell due and the seat answered its re-probe (one
    /// cheap ungoverned call): it is back on the run's roster, for routing and as a judge.
    /// `reason` is the bench it had. Additive: a new frame. Also sent when a PERSON brings back a
    /// seat this run took out for silence: then `by` names them (absent on a re-probe).
    SeatBenchLifted {
        session: String,
        /// The unit whose attempt ran the re-probe.
        ord: u32,
        cli: String,
        reason: String,
        by: Option<String>,
    },
    /// A seat's container image was not on the container runtime when its unit was dispatched (its
    /// first use, or a runtime's image cleanup deleted it) and the engine built it before the
    /// seat ran, `secs` long: the unit waited for the build, it did not fail. `image` is the tag
    /// built. Additive: a new frame.
    SeatImageRebuilt {
        session: String,
        ord: u32,
        cli: String,
        image: String,
        secs: u64,
    },
    /// Where the engine's arm of a unit's seat spent its time (k8s-final: phase C measured 51 s from
    /// dispatch to the seat pod's creation, and nothing said where it went). Emitted once per arm:
    /// `ok` = the seat pod armed (a later admission check may still refuse the unit, and says so
    /// itself), else the arm was refused; `phases` in order, each charged the time since the
    /// previous one ended (the time after the last as `unmarked`), `totalMs` the whole arm.
    /// Additive: a new frame.
    SeatArmTimed {
        session: String,
        ord: u32,
        cli: String,
        ok: bool,
        total_ms: u64,
        phases: Vec<ArmPhase>,
    },
    /// (PRODUCT-WORKS J4) A seat-container unit failed while the host's container runtime was
    /// not answering (a desktop runtime restarting): an infrastructure fault, not the seat's. The
    /// runner waits for the runtime with backoff, within a bounded window, and re-runs the unit on
    /// the SAME seat when it is back; the seat is never benched, struck or failed over for it.
    /// `phase`: `waiting` (each probe that found it down), `recovered` (it answered again; the unit
    /// re-runs), `unavailable` (the window ran out; the unit stops at a gate as an infrastructure
    /// problem). `waitedSecs` since the wait began; `windowSecs` the bound. Additive: a new frame.
    ContainerRuntimeWait {
        session: String,
        ord: u32,
        attempt: u32,
        cli: String,
        phase: String,
        waited_secs: u64,
        window_secs: u64,
    },
    /// (core#2182) A mapping run's team graph lease re-take found a writer (a bound Tool step or a
    /// base index, on this or another daemon) holding the graph's write lock: the run's dispatch is
    /// held and the re-take is tried again every few seconds; the run is not failed. `phase`:
    /// `waiting` (when the dispatch is held, and again every 30 s while it is, so a wait is never
    /// mistaken for a stuck run), `held` (the lease is taken and checked; the unit is dispatched). `sinceMs` is when the wait began
    /// (epoch ms), `waitedSecs` how long it has waited. A refused re-take fails the run instead
    /// (`SessionFailed`). Additive: a new frame.
    TeamGraphLeaseWait {
        session: String,
        phase: String,
        since_ms: i64,
        waited_secs: u64,
        message: String,
    },
    /// (core#500) A late `ApplyStepResult` from a killed or superseded tool attempt was silently
    /// discarded with no state change. Fires in two cases: (1) the run is already terminal when the
    /// result arrives — the killed attempt posted back AFTER `RunCancelled`; (2) the session's
    /// attempt count advanced past `attempt` — a superseded attempt from `ReassignUnit` returned
    /// late. `reason` is `"cancelled"` (terminal run) or `"superseded"` (attempt guard).
    /// `unit_ix` is the 0-based cursor index (matches `session.unit_ix`).
    ToolResultDiscarded {
        session: String,
        unit_ix: usize,
        attempt: u32,
        reason: String,
    },
    /// Something went wrong (surfaced to the operator rather than swallowed).
    Error {
        session: Option<String>,
        message: String,
    },
    // ── PTY terminal sessions (DES-TERMINAL-001) — ride the same single ordered emit point ──
    /// A PTY terminal session opened; its child is running in `cwd`.
    TerminalOpened { id: String, cwd: String },
    /// A chunk of raw PTY output. `bytes_b64` is the raw bytes base64-encoded (CoreEvent → tagged
    /// JSON can't carry a `Vec<u8>` cleanly). `seq` is per-terminal, monotonically increasing —
    /// assigned on the single actor thread so the output stream stays ordered.
    TerminalOutput {
        id: String,
        seq: u64,
        bytes_b64: String,
    },
    /// A PTY terminal session ended (its child exited, or it was closed/reaped). `status` is the
    /// child's exit code when known.
    TerminalExited { id: String, status: Option<i32> },
    // ── Campaign DAG scheduler (DES-CAMPAIGN-001) — ride the same single ordered emit point ──
    /// A campaign was validated + launched; its in-degree-0 nodes are being dispatched.
    CampaignLaunched { campaign: String },
    /// A node's every dependency cleared — it is `Ready` and queued for a concurrency slot.
    CampaignNodeReady { campaign: String, node: String },
    /// A node's Run was dispatched (`dispatch()` is the sole launcher). `run_id` is the node's live
    /// Run — per-node CLI output rides the existing `CliOutputDelta` tagged with this id.
    CampaignNodeStarted {
        campaign: String,
        node: String,
        run_id: String,
    },
    /// A HITL gate opened INSIDE a node's Run: the node is `AwaitingHuman` (its slot is freed so
    /// independent nodes run). The operator resolves it via `confirm_campaign_gate` (Approve/Reject).
    CampaignNodeAwaitingHuman {
        campaign: String,
        node: String,
        run_id: String,
        prompt: String,
    },
    /// A node reached `Completed`.
    CampaignNodeCompleted { campaign: String, node: String },
    /// A node reached `Failed`.
    CampaignNodeFailed { campaign: String, node: String },
    /// A node was `Blocked` — a transitive `OnSuccess` dependency failed (continue-independent).
    CampaignNodeBlocked { campaign: String, node: String },
    /// The campaign paused (human-gate-on-failure, or an operator `PauseCampaign`).
    CampaignPaused { campaign: String },
    /// The campaign finished with no hard failure (`Completed` — all nodes done — or
    /// `PartiallyCompleted` — some blocked/failed under continue-independent). The precise status is
    /// readable via `campaign_status`.
    CampaignCompleted { campaign: String },
    /// The campaign failed (fail-fast tripped, or an aborted human-gate).
    CampaignFailed { campaign: String },
    /// The campaign was cancelled by the operator.
    CampaignCancelled { campaign: String },
    // ── ACP elicitation (DES-002) ────────────────────────────────────────────────────────────────
    /// An ACP adapter sent `elicitation/create` (e.g. `claude-agent-acp` bridging the model's
    /// `AskUserQuestion` tool, core#594); wicked-core minted an `elicitationId` and is now waiting
    /// for the operator to respond. `session` is the `run_id`.
    /// `options` and `prop_type` are ALWAYS explicit in the wire JSON (`null`, never absent key) so
    /// crew's `ElicitationCache` has a stable shape to parse (I-1 / I-5).
    ElicitationCreated {
        session: String,
        /// The epoch the actor allocated for this elicitation turn (non-zero for ACP bus dispatch).
        epoch: u64,
        /// Wicked-core–minted opaque identifier — distinct from the JSON-RPC `id` of the
        /// `elicitation/create` request (I-1).
        elicitation_id: String,
        /// Human-readable prompt from the MCP server (capped at 8 KB, byte-length; I-5).
        message: String,
        /// Predefined selection options, if any (≤ 100 entries; entries > 512 bytes dropped; I-5).
        options: Option<Vec<String>>,
        /// The JSON Schema `type` of the single answerable property, if the schema carried one:
        /// `"string"`, or `"array"` for a multi-select (the chosen option is delivered as a
        /// one-element array). `None` when no type constraint was specified.
        prop_type: Option<String>,
        /// (C3, additive) The index into `options` of the option the PRODUCER of the options
        /// recommends — the field's own JSON Schema `default`, when it names one of the delivered
        /// options. `None` (ABSENT on the wire) ⇒ nothing is preselected.
        recommended: Option<u32>,
        /// (ask, additive) `"ask"` for a seat's MCP `ask` question; absent for every other producer.
        source: Option<String>,
        /// (ask, additive) The asking unit's ordinal and dispatch attempt.
        ord: Option<u32>,
        attempt: Option<u32>,
        /// (ask, additive) The seat key that asked (the roster instance, e.g. `pi` or `codex#2`):
        /// the unit's seat for that attempt, so a consumer names the asker without reading which
        /// seat the run is running now. Absent for every other producer.
        seat: Option<String>,
        /// (guided asks, additive) A multi-select: the answer picks `min..=max` of `options` and is
        /// recorded as a JSON array of them (`propType: "array"`). Absent for a single choice or free text.
        multi: Option<crate::ask::AskMulti>,
    },
    /// The elicitation identified by `elicitation_id` reached a terminal state. `session` is the
    /// `run_id`. `action` mirrors the resolved `action` field from the `elicitation/create`
    /// response. `reason` is one of: `"human"`, `"session_prompt"`, `"timeout"`, `"teardown"`,
    /// `"adapter_write_failure"`.
    ElicitationResolved {
        session: String,
        elicitation_id: String,
        action: String,
        reason: String,
        answer: Option<String>,
        held_ms: Option<u64>,
    },
}

/// Render a [`crate::domain::UnitDenial`] in the events wire's camelCase convention (the persisted
/// unit record keeps serde's snake_case; the event stream is camelCase throughout, so the same
/// structure is spelled per-surface rather than leaking one convention into the other).
/// The wire form of one changed path on `evaluatorMutatedWorktree`.
fn changed_path_json(c: &crate::worktree_guard::ChangedPath) -> serde_json::Value {
    serde_json::json!({ "status": c.status, "path": c.path })
}

/// The wire form of one check run on `repoChecksEvaluated` — camelCase like every other event
/// field, tails included verbatim (already bounded by `repo_checks::TAIL_BYTES`).
fn check_run_json(c: &crate::repo_checks::CheckRun) -> serde_json::Value {
    let mut v = check_run_fields(c);
    // (power-speed-2, additive) A check this floor did NOT run — its duration, exit and retries are
    // the creator floor's it was reused from. Absent on every check that ran here.
    if let Some(r) = &c.reused_from {
        v["reusedFrom"] =
            serde_json::json!({ "phase": r.phase, "ord": r.ord, "attempt": r.attempt });
    }
    // (core#1208, additive) A hand-off round's check that ran only what the round's change
    // reaches, and the earlier floor whose pass stands for the rest. Absent on every other check.
    if let Some(d) = &c.delta {
        v["delta"] = serde_json::json!({
            "fromTree": d.from_tree, "phase": d.phase, "ord": d.ord, "attempt": d.attempt,
            "changed": d.changed, "changedCount": d.changed_count,
        });
    }
    v
}

fn check_run_fields(c: &crate::repo_checks::CheckRun) -> serde_json::Value {
    serde_json::json!({
        "name": c.name,
        "argv": c.argv,
        "source": c.source,
        "exitCode": c.exit_code,
        "timedOut": c.timed_out,
        "spawnError": c.spawn_error,
        "durationMs": c.duration_ms,
        "stdoutTail": c.stdout_tail,
        "stderrTail": c.stderr_tail,
        // core#469 / F-RC2-009 (additive): the classification and the bound, on every check.
        "outcome": c.outcome(),
        "boundS": c.bound_s,
        "boundNote": c.bound_note,
        "failureIds": c.failure_ids,
        // core#1172 (additive): what the check's own retry cleared — flaky, passed on retry.
        "flakyIds": c.flaky_ids,
        // core#1198 (additive): a run of a failing set only (`{by, ids}`), the engine's retry of
        // this check (`{durationMs, exitCode, timedOut, failureIds, scope, wholeBecause}`), and
        // whether the repo declares that the check retries its own failures.
        "scope": c.scope.as_ref().map(run_scope_json),
        "retry": c.retry.as_ref().map(|r| serde_json::json!({
            "durationMs": r.duration_ms,
            "exitCode": r.exit_code,
            "timedOut": r.timed_out,
            "failureIds": r.failure_ids,
            "scope": r.scope.as_ref().map(run_scope_json),
            "wholeBecause": r.whole_because,
        })),
        "selfRetry": c.self_retry,
        // core#1186 (additive): the check's directory when its failure ids were shown to be the
        // whole, file-qualified account of its failures; `null` otherwise.
        "failuresCompleteIn": c.failures_complete_in,
        "classification": c.classification,
        "preExisting": c.pre_existing,
        "regressions": c.regressions,
        "base": c.base.as_deref().map(base_run_json),
        // core#546 (deprecated by DES-FLOOR-V2: always `[]` now) and the decision's further runs
        // (the excluded run, the identical retry).
        "envCannotRun": c.env_cannot_run,
        "reruns": c.reruns.iter().map(check_run_json).collect::<Vec<_>>(),
        // DES-FLOOR-V2 (additive): the floor's machine-readable decision — `null` on a nested
        // run and on a record from before it.
        "decision": c.decision.as_ref().map(check_decision_json),
        // core#1187 (additive): what the engine selected for a cargo workspace test at the
        // creator floor, and why — `null` for every other check.
        "selection": c.selection.as_ref().map(test_selection_json),
    })
}

/// The wire form of the engine's affected-set selection (`checks[].selection`, core#1187).
fn test_selection_json(s: &crate::floor_affected::TestSelection) -> serde_json::Value {
    serde_json::json!({
        "mode": s.mode,
        "reason": s.reason,
        "packages": s.packages,
        "targets": s.targets,
        "tests": s.tests,
        "testCount": s.test_count,
        "changedSymbols": s.changed_symbols,
        "reachedSymbols": s.reached_symbols,
    })
}

/// The wire form of a failing-set run's scope (core#1198).
fn run_scope_json(s: &crate::repo_checks::RunScope) -> serde_json::Value {
    serde_json::json!({ "by": s.by, "ids": s.ids })
}

/// The wire form of the floor's decision on one check (`checks[].decision`).
fn check_decision_json(d: &crate::repo_checks::CheckDecision) -> serde_json::Value {
    serde_json::json!({
        "outcome": d.outcome,
        "baseSha": d.base_sha,
        "baseFailing": d.base_failing,
        "excluded": d.excluded,
        "logRefs": d.log_refs.iter().map(|r| serde_json::json!({
            "attempt": r.attempt,
            "stream": r.stream,
            "sha256": r.sha256,
            "bytes": r.bytes,
            "truncated": r.truncated,
        })).collect::<Vec<_>>(),
        "flaky": d.flaky,
        "reason": d.reason,
        // DES-BUILD-GUIDE (additive): the base's build guide for this check.
        "guide": d.guide.as_ref().map(|g| serde_json::json!({
            "present": g.present,
            "usable": g.usable,
            "reason": g.reason,
        })),
    })
}

/// The wire form of the same check run on the run BASE (`checks[].base`).
fn base_run_json(b: &crate::repo_checks::BaseRun) -> serde_json::Value {
    serde_json::json!({
        "head": b.head,
        "cached": b.cached,
        "run": b.run.as_ref().map(check_run_json),
        "error": b.error,
    })
}

/// The wire form of a judged "pre-existing" claim (`repoChecksEvaluated.claim`).
fn claim_check_json(c: &crate::repo_checks::ClaimCheck) -> serde_json::Value {
    serde_json::json!({
        "phrase": c.phrase,
        "check": c.check,
        "verdict": c.verdict,
    })
}

/// The wire form of the floor's environment record (`repoChecksEvaluated.env`).
fn floor_env_json(e: &crate::repo_checks::FloorEnv) -> serde_json::Value {
    serde_json::json!({
        "home": e.home,
        "tmpdir": e.tmpdir,
        "locale": e.locale,
        "network": e.network,
        "sandboxLevel": e.sandbox_level,
        "path": e.path,
        "passthrough": e.passthrough,
    })
}

fn denial_json(d: &crate::domain::UnitDenial) -> serde_json::Value {
    let mut json = serde_json::json!({
        "source": d.source,
        "reason": d.reason,
        "claimId": d.claim_id,
        "ruleIds": d.rule_ids,
        "deniedTool": d.denied_tool,
        "phase": d.phase,
    });
    if let Some(refused) = &d.refused {
        json["refused"] = serde_json::to_value(refused).expect("refused call serializes");
    }
    json
}

/// (core#759) The answers a gate of `gate_kind` accepts, in the order a client offers them, and
/// the index of the recommended one — for the kinds whose answers are fixed by the kind alone.
/// `team_dispute` (the gate approved the work; a teamed unit's ledger holds an unresolved HIGH):
/// approve / request_changes / reject, recommending `request_changes` — the honest answer to a
/// verified finding is usually to send it back, and a careless Approve waves it through.
pub(crate) fn gate_choices(gate_kind: &str) -> Option<(&'static [&'static str], usize)> {
    match gate_kind {
        "team_dispute" => Some((&["approve", "request_changes", "reject"], 1)),
        _ => None,
    }
}

/// (core#1643) Event members that are DATA, never seat prose: engine-minted identities and refs
/// that clients compare, key on, look up or hand back (run/session ids, seat keys, the elicitation
/// id, workflow/skill refs, git refs/shas/trees, the gate kind and its answer tokens `choices`, finding
/// ids). The redactor's prefix rules would cut a branch such as `feature/sk-<20 chars>`, which would
/// break the lookup. They pass `to_json` byte-identical; every other string is redacted. Elicitation
/// `options` are NOT here: they are shown redacted and compared redacted (`tool_activity::original_option`).
const EVENT_DATA_KEYS: &[&str] = &[
    "type",
    "session",
    "runId",
    "state",
    "signal",
    "gateKind",
    "cli",
    "cliKey",
    "seat",
    "recipientCli",
    "previousCli",
    "newCli",
    "judgeCli",
    "workflowId",
    "skillRef",
    "suggestionRef",
    "elicitationId",
    "terminalId",
    "acpSessionId",
    "baseRef",
    "baseCommit",
    "localHead",
    "runBranch",
    "head",
    "sha",
    "tree",
    "treeBefore",
    "treeAfter",
    "baseBefore",
    "baseAfter",
    "beforeTree",
    "afterTree",
    "contentHash",
    "choices",
    "findingIds",
];

impl CoreEvent {
    /// Serialize to the tagged JSON object (`{ "type": "...", ...fields }`) that IS this event's
    /// wire identity — the shape the studio's `/ws` stream carries and the shape the durable event
    /// log ([`crate::event_log`]) records. `CoreEvent` is deliberately not `serde::Serialize`
    /// (variant names are snake_cased and several fields are reshaped for JS), so every variant is
    /// mapped by hand.
    ///
    /// One mapping, two consumers, on purpose (FINDING-014). This previously lived PRIVATE inside the
    /// napi bridge, so core had no way to name its own events — which is how the daemon came to invent
    /// its own vocabulary (`routingDecided`) for evidence it re-derived from unit records instead of
    /// reading a real event trail. Anything that needs to name a `CoreEvent` now goes through here, so
    /// the log, the socket, and the evidence bundle cannot drift apart.
    ///
    /// The object this returns is also what the log routes on. [`crate::event_log::run_key`] picks
    /// the per-run file by reading `session` — or `runId`, for campaign node events — straight out
    /// of it, rather than re-matching the enum: a second hand-written per-variant match would be a
    /// second thing to forget to update. (`type` names the event; it is not the routing key.)
    ///
    /// `runId`, not `run_id`: the emitted JSON is camelCase throughout, and an earlier cut of
    /// `run_key` looked for a key this function emits nowhere.
    ///
    /// The match is EXHAUSTIVE and must stay that way. `CoreEvent` is `#[non_exhaustive]`, so while
    /// this lived outside the crate it needed catch-all arms — and a variant nobody had mapped
    /// serialized as `{"type":"unknown"}`, a silent hole in the very trail this is the evidence for.
    /// In the defining crate `non_exhaustive` does not apply, so those arms are dead and have been
    /// removed: adding a variant without mapping it is now a BUILD failure, not a mystery event.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        let mut value = match self {
            CoreEvent::Heartbeat => json!({ "type": "heartbeat" }),
            CoreEvent::SessionStarted {
                session,
                problem,
                workflow_id,
                cli_count,
                governed,
                entity_mode,
                assurance,
            } => {
                json!({
                    "type": "sessionStarted",
                    "session": session,
                    "problem": problem,
                    "workflowId": workflow_id,
                    "cliCount": cli_count,
                    "governed": governed,
                    "entityMode": entity_mode,
                    "assurance": assurance,
                })
            }
            CoreEvent::UnitPlanned {
                session,
                ord,
                description,
                stage,
                role,
                gate,
                skill_ref,
                has_validator_pin,
                executor_type,
            } => json!({
                "type": "unitPlanned",
                "session": session,
                "ord": ord,
                "description": description,
                "stage": stage,
                "role": role,
                "gate": gate,
                "skillRef": skill_ref,
                "hasValidatorPin": has_validator_pin,
                "executorType": executor_type,
            }),
            CoreEvent::UnitDistributed {
                session,
                ord,
                cli,
                routing_method,
                agreement_pct,
                returned,
                seated,
                dissent,
                degraded_reason,
                seat_constraint,
                distinctness_fallback,
                pool,
            } => {
                json!({
                    "type": "unitDistributed",
                    "session": session,
                    "ord": ord,
                    "cli": cli,
                    "routingMethod": routing_method,
                    "agreementPct": agreement_pct,
                    "returned": returned,
                    "seated": seated,
                    "dissent": dissent,
                    "degradedReason": degraded_reason,
                    // Emitted unconditionally (null when unconstrained), like `degradedReason`: a
                    // consumer never has to guess whether absence means "no constraint" or "field
                    // not sent" (core#401).
                    "seatConstraint": seat_constraint,
                    // (core#461, core#591) Same rule: a consumer keys on the TOKEN —
                    // `"creator_seat"` or `"same_cli_instance"` — never on prose.
                    "distinctnessFallback": distinctness_fallback,
                    // (core#810) Same rule: `null` = a pool of 1 (or a tool unit), never absent.
                    "pool": pool.as_ref().map(|p| json!({
                        "requested": p.requested,
                        "seated": p.seated,
                        "monitors": p.monitors,
                        "missing": p.missing,
                        "shortfall": p.shortfall,
                    })),
                })
            }
            CoreEvent::StandInSeated {
                session,
                ord,
                binding,
                label,
            } => json!({
                "type": "standInSeated",
                "session": session,
                "ord": ord,
                "binding": binding,
                "label": label,
            }),
            CoreEvent::StandInsGranted {
                session,
                ord,
                consent,
            } => json!({
                "type": "standInsGranted",
                "session": session,
                "ord": ord,
                "consent": consent,
            }),
            CoreEvent::CouncilConvened { session, ord, clis } => json!({
                "type": "councilConvened",
                "session": session,
                "ord": ord,
                "clis": clis,
            }),
            CoreEvent::CouncilDeliberated {
                session,
                ord,
                round,
                agreement_pct,
                needed_pct,
                votes,
            } => json!({
                "type": "councilDeliberated",
                "session": session,
                "ord": ord,
                "round": round,
                "agreementPct": agreement_pct,
                "neededPct": needed_pct,
                "votes": votes,
            }),
            CoreEvent::CouncilSeatFailed {
                session,
                ord,
                round,
                cli,
                kind,
                exit_code,
                stderr,
                stdout,
                detail,
                reason,
                latency_ms,
            } => json!({
                "type": "councilSeatFailed",
                "session": session,
                "ord": ord,
                "round": round,
                "cli": cli,
                "kind": kind,
                "exitCode": exit_code,
                "stderr": stderr,
                "stdout": stdout,
                "detail": detail,
                "reason": reason,
                "latencyMs": latency_ms,
            }),
            CoreEvent::CouncilVoted {
                session,
                ord,
                consensus,
                agreement_pct,
                votes,
                seated,
            } => json!({
                "type": "councilVoted",
                "session": session,
                "ord": ord,
                "consensus": consensus,
                "agreementPct": agreement_pct,
                "votes": votes,
                "seated": seated,
            }),
            CoreEvent::UnitExecuting { session, ord } => {
                json!({ "type": "unitExecuting", "session": session, "ord": ord })
            }
            CoreEvent::CliOutputDelta {
                session,
                ord,
                chunk,
            } => {
                json!({ "type": "cliOutputDelta", "session": session, "ord": ord, "chunk": chunk })
            }
            // The throttled live-output stream (see the variant docs). camelCase tag like every
            // other variant; `attempt` rides so consumers can discard superseded-attempt output.
            CoreEvent::UnitOutputDelta {
                session,
                ord,
                attempt,
                text,
            } => json!({
                "type": "unitOutputDelta",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "text": text,
            }),
            CoreEvent::GateDecided {
                session,
                ord,
                allow,
            } => json!({ "type": "gateDecided", "session": session, "ord": ord, "allow": allow }),
            CoreEvent::GateAnswerRefused {
                session,
                ord,
                expected_ord,
                expected_plan_rev,
                reason,
                by,
            } => json!({
                "type": "gateAnswerRefused", "session": session, "ord": ord,
                "expectedOrd": expected_ord, "expectedPlanRev": expected_plan_rev,
                "reason": reason, "by": by,
            }),
            // (DES-STUDIO-COCKPIT-001 §3 B1) The gate's DEPTH alongside `gateDecided`. camelCase fields;
            // `criterion`/`agentVerdict`/`agentReasoning`/`denialReason` are nullable (Option → null),
            // `evaluatorPass` is a nullable bool (`None` = the evaluator≠creator pass did not run).
            // `evaluatorPolicies` is the applicable-policy id list; EMPTY alongside `evaluatorPass: true`
            // means nothing applied — a default-allow, not an enforced pass (FINDING-025).
            // `denial` (usability review #1) is the machine-readable twin of `denialReason` —
            // `{source, reason, claimId, ruleIds, deniedTool, phase}`, camelCase like every event
            // field, nullable; consumers of the prose keep working.
            CoreEvent::GateEvaluated {
                session,
                ord,
                criterion,
                has_deterministic_floor,
                deterministic_pass,
                agent_verdict,
                agent_reasoning,
                evaluator_pass,
                evaluator_policies,
                denial_reason,
                denial,
                combined,
                judge_cli,
                judge_distinct,
                ungated,
                ungated_reason,
                floor_note,
                judge_skipped_reason,
                evaluator_verdict,
                assurance,
            } => json!({
                "type": "gateEvaluated",
                "assurance": assurance,
                "session": session,
                "ord": ord,
                "criterion": criterion,
                "hasDeterministicFloor": has_deterministic_floor,
                "deterministicPass": deterministic_pass,
                "agentVerdict": agent_verdict,
                "agentReasoning": agent_reasoning,
                "evaluatorPass": evaluator_pass,
                "evaluatorPolicies": evaluator_policies,
                "denialReason": denial_reason,
                "denial": denial.as_ref().map(denial_json),
                "combined": combined,
                "judgeCli": judge_cli,
                "judgeDistinct": judge_distinct,
                "ungated": ungated,
                "ungatedReason": ungated_reason,
                "floorNote": floor_note,
                "judgeSkippedReason": judge_skipped_reason,
                // (DES-L1 PR-1A) The evaluator's own verdict token; `null` when unread or missing.
                "evaluatorVerdict": evaluator_verdict,
            }),
            // (DES-STUDIO-COCKPIT-001 §3 B2) Durable-rework signal — emitted at every dispatch; `attempt>0`
            // marks a re-dispatch.
            CoreEvent::UnitDispatched {
                session,
                ord,
                attempt,
                base_skill,
            } => {
                // (core#468) `baseSkill` is emitted unconditionally — `null` when the run has
                // none — the `degradedReason` rule: a consumer never guesses whether an absent
                // key means "no base skill" or "field not sent".
                json!({
                    "type": "unitDispatched",
                    "session": session,
                    "ord": ord,
                    "attempt": attempt,
                    // (#479, DES-L4 PR-⑥) `handed` rides beside name/role — additive.
                    "baseSkill": base_skill
                        .as_ref()
                        .map(|b| json!({ "name": b.name, "role": b.role, "handed": b.handed })),
                })
            }
            // (DES-STUDIO-COCKPIT-001 §3 B3) Token/cost burn for one unit run. `costUsd` is nullable
            // (`None` → null when the CLI reports no cost and no price table resolves it).
            CoreEvent::CliUsage {
                session,
                ord,
                attempt,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cost_usd,
            } => json!({
                "type": "cliUsage",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "inputTokens": input_tokens,
                "outputTokens": output_tokens,
                "cacheReadTokens": cache_read_tokens,
                "cacheCreationTokens": cache_creation_tokens,
                "costUsd": cost_usd,
            }),
            CoreEvent::CliUsageUnreported {
                session,
                ord,
                attempt,
                cli,
            } => json!({
                "type": "cliUsageUnreported",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
            }),
            // (DES-STUDIO-COCKPIT-001 §3 B4) The data files a unit's CLI touched.
            CoreEvent::DataUsed {
                session,
                ord,
                files,
            } => json!({ "type": "dataUsed", "session": session, "ord": ord, "files": files }),
            // (FINDING-046) The tool names a unit's CLI invoked this attempt.
            CoreEvent::ToolInvoked {
                session,
                ord,
                attempt,
                tools,
            } => {
                json!({ "type": "toolInvoked", "session": session, "ord": ord, "attempt": attempt, "tools": tools })
            }
            CoreEvent::UnitDone { session, ord } => {
                json!({ "type": "unitDone", "session": session, "ord": ord })
            }
            CoreEvent::UnitDenied { session, ord } => {
                json!({ "type": "unitDenied", "session": session, "ord": ord })
            }
            CoreEvent::AwaitingHuman {
                session,
                ord,
                reviewing_ord,
                prompt,
                gate_kind,
                finding_ids,
                consent,
                repeat,
                gate_seq,
            } => {
                let mut j = json!({ "type": "awaitingHuman", "session": session, "ord": ord, "reviewingOrd": reviewing_ord, "prompt": prompt, "gateKind": gate_kind, "gateSeq": gate_seq });
                if let Some(offer) = consent {
                    for (k, v) in crate::consent_plan::event_fields(offer) {
                        j[k] = v;
                    }
                }
                if let Some(signal) = repeat {
                    for (k, v) in crate::repeat::event_fields(signal) {
                        j[k] = v;
                    }
                }
                if !finding_ids.is_empty() {
                    j["findingIds"] = json!(finding_ids);
                }
                // (core#759) A gate whose answers are fixed by its kind names them, so a client
                // never parses the prompt's prose for the middle arm. ABSENT for every other kind
                // (a `null` would read as a free-text gate).
                if let Some((choices, recommended)) = gate_choices(gate_kind) {
                    j["choices"] = json!(choices);
                    j["recommended"] = json!(recommended);
                }
                j
            }
            CoreEvent::Resumed { session, ord } => {
                json!({ "type": "resumed", "session": session, "ord": ord })
            }
            CoreEvent::RunCancelled {
                session,
                tool_children_killed,
            } => {
                json!({ "type": "runCancelled", "session": session, "toolChildrenKilled": tool_children_killed })
            }
            CoreEvent::SessionFailed { session, ord } => {
                json!({ "type": "sessionFailed", "session": session, "ord": ord })
            }
            CoreEvent::RepoRegistered { repo_ref } => {
                json!({ "type": "repoRegistered", "repoRef": repo_ref })
            }
            CoreEvent::SessionCompleted { session } => {
                json!({ "type": "sessionCompleted", "session": session })
            }
            CoreEvent::PowerIntakePlanned { session, ord, plan } => json!({
                "type": "powerIntakePlanned",
                "session": session,
                "ord": ord,
                "plan": serde_json::to_value(plan.as_ref()).unwrap_or(serde_json::Value::Null),
            }),
            CoreEvent::RigorRescored { session, change } => json!({
                "type": "rigorRescored",
                "session": session,
                "change": serde_json::to_value(change.as_ref()).unwrap_or(serde_json::Value::Null),
            }),
            CoreEvent::PowerCheckpointReached {
                session,
                ord,
                checkpoint,
                turn,
                trigger,
                head,
                picked,
                rigor,
                paused,
                pause,
                at,
            } => json!({
                "type": "powerCheckpointReached",
                "session": session,
                "ord": ord,
                "checkpoint": checkpoint,
                "turn": turn,
                "trigger": trigger,
                "head": head,
                "picked": picked,
                "rigor": rigor,
                "paused": paused,
                "pause": pause.as_ref().and_then(|p| serde_json::to_value(p.as_ref()).ok()),
                "at": at,
            }),
            CoreEvent::PowerTurnStarted {
                session,
                ord,
                attempt,
                turn,
                cli,
            } => json!({
                "type": "powerTurnStarted",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "turn": turn,
                "cli": cli,
            }),
            CoreEvent::PowerTurnCompleted {
                session,
                ord,
                attempt,
                turn,
                cli,
                outcome,
                summary,
            } => json!({
                "type": "powerTurnCompleted",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "turn": turn,
                "cli": cli,
                "outcome": outcome,
                "summary": summary,
            }),
            CoreEvent::PowerWorkingNotes {
                session,
                ord,
                attempt,
                turn,
                seat,
                at,
                approach,
                decisions,
            } => json!({
                "type": "powerWorkingNotes",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "turn": turn,
                "seat": seat,
                "at": at,
                "approach": approach,
                "decisions": decisions
                    .iter()
                    .map(|(text, why)| json!({ "text": text, "why": why }))
                    .collect::<Vec<_>>(),
            }),
            CoreEvent::UnitReviewStarted {
                session,
                ord,
                attempt,
                reviewer,
            } => json!({
                "type": "unitReviewStarted",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "reviewer": reviewer,
            }),
            CoreEvent::ToolActivity {
                session,
                ord,
                attempt,
                cli,
                at,
                id,
                state,
                kind,
                tool,
                target,
                ok,
                duration_ms,
            } => json!({
                "type": "toolActivity",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "at": at,
                "id": id,
                "state": state,
                "kind": kind,
                "tool": tool,
                "target": target,
                "ok": ok,
                "durationMs": duration_ms,
            }),
            CoreEvent::SkillUsed {
                session,
                ord,
                attempt,
                cli,
                signal,
                skill,
                via,
                how,
                script,
                gen,
                source,
            } => json!({
                "type": "skillUsed",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "signal": signal,
                "skill": skill,
                "via": via,
                "how": how,
                "script": script,
                "gen": gen,
                "source": source,
            }),
            CoreEvent::UsageProgress {
                session,
                ord,
                attempt,
                at,
                input_tokens,
                output_tokens,
                cost_usd,
            } => json!({
                "type": "usageProgress",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "at": at,
                "inputTokens": input_tokens,
                "outputTokens": output_tokens,
                "costUsd": cost_usd,
            }),
            CoreEvent::PowerActivity {
                session,
                ord,
                turn,
                at,
                kind,
                path,
                added,
                removed,
                sha,
                subject,
            } => json!({
                "type": "powerActivity",
                "session": session,
                "ord": ord,
                "turn": turn,
                "at": at,
                "kind": kind,
                "path": path,
                "added": added,
                "removed": removed,
                "sha": sha,
                "subject": subject,
            }),
            CoreEvent::PowerHandoffStepped {
                session,
                round,
                max_rounds,
                step,
            } => json!({
                "type": "powerHandoffStepped",
                "session": session,
                "round": round,
                "maxRounds": max_rounds,
                "step": serde_json::to_value(step.as_ref()).unwrap_or(serde_json::Value::Null),
            }),
            CoreEvent::PowerToggled { session, toggle } => json!({
                "type": "powerToggled",
                "session": session,
                "toggle": serde_json::to_value(toggle.as_ref()).unwrap_or(serde_json::Value::Null),
            }),
            CoreEvent::WorkerMessageQueued {
                session,
                message,
                target,
            } => json!({
                "type": "workerMessageQueued",
                "session": session,
                "message": message,
                "target": target,
            }),
            CoreEvent::WorkerMessageInjected {
                session,
                message,
                target,
            } => json!({
                "type": "workerMessageInjected",
                "session": session,
                "message": message,
                "target": target,
            }),
            CoreEvent::RunContextSet {
                session,
                version,
                sections,
                chars,
            } => json!({
                "type": "runContextSet",
                "session": session,
                "version": version,
                "sections": sections,
                "chars": chars,
            }),
            CoreEvent::RunContextDelivered {
                session,
                ord,
                version,
                recipient_cli,
                recipient,
            } => json!({
                "type": "runContextDelivered",
                "session": session,
                "ord": ord,
                "version": version,
                "recipientCli": recipient_cli,
                "recipient": recipient,
            }),
            CoreEvent::UnitReassigned {
                session,
                ord,
                attempt,
                previous_cli,
                new_cli,
                previous_attempt_reaped,
                distinctness_fallback,
                superseded_attempt,
            } => json!({
                "type": "unitReassigned",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "previousCli": previous_cli,
                "newCli": new_cli,
                "previousAttemptReaped": previous_attempt_reaped,
                "distinctnessFallback": distinctness_fallback,
                "supersededAttempt": superseded_attempt,
            }),
            CoreEvent::SupersededWorkerExited {
                session,
                ord,
                attempt,
            } => json!({
                "type": "supersededWorkerExited",
                "session": session,
                "ord": ord,
                "attempt": attempt,
            }),
            CoreEvent::SeatBenched {
                session,
                ord,
                cli,
                reason,
                source,
                benched_until_ms,
            } => json!({
                "type": "seatBenched",
                "session": session,
                "ord": ord,
                "cli": cli,
                "reason": reason,
                "source": source,
                "benchedUntilMs": benched_until_ms,
            }),
            CoreEvent::SeatBenchLifted {
                session,
                ord,
                cli,
                reason,
                by,
            } => {
                let mut frame = json!({
                    "type": "seatBenchLifted",
                    "session": session,
                    "ord": ord,
                    "cli": cli,
                    "reason": reason,
                });
                if let Some(by) = by {
                    frame["by"] = json!(by);
                }
                frame
            }
            CoreEvent::SeatImageRebuilt {
                session,
                ord,
                cli,
                image,
                secs,
            } => json!({
                "type": "seatImageRebuilt",
                "session": session,
                "ord": ord,
                "cli": cli,
                "image": image,
                "secs": secs,
            }),
            CoreEvent::SeatArmTimed {
                session,
                ord,
                cli,
                ok,
                total_ms,
                phases,
            } => json!({
                "type": "seatArmTimed",
                "session": session,
                "ord": ord,
                "cli": cli,
                "ok": ok,
                "totalMs": total_ms,
                "phases": phases
                    .iter()
                    .map(|p| json!({"name": p.name, "ms": p.ms, "detail": p.detail}))
                    .collect::<Vec<_>>(),
            }),
            CoreEvent::ContainerRuntimeWait {
                session,
                ord,
                attempt,
                cli,
                phase,
                waited_secs,
                window_secs,
            } => json!({
                "type": "containerRuntimeWait",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "phase": phase,
                "waitedSecs": waited_secs,
                "windowSecs": window_secs,
            }),
            CoreEvent::TeamGraphLeaseWait {
                session,
                phase,
                since_ms,
                waited_secs,
                message,
            } => json!({
                "type": "teamGraphLeaseWait",
                "session": session,
                "phase": phase,
                "sinceMs": since_ms,
                "waitedSecs": waited_secs,
                "message": message,
            }),
            CoreEvent::ToolResultDiscarded {
                session,
                unit_ix,
                attempt,
                reason,
            } => json!({
                "type": "toolResultDiscarded",
                "session": session,
                "unitIx": unit_ix,
                "attempt": attempt,
                "reason": reason,
            }),
            CoreEvent::Error { session, message } => {
                json!({ "type": "error", "session": session, "message": message })
            }
            // PTY terminal sessions (DES-TERMINAL-001). Mapped minimally to keep this exhaustive match
            // compiling now that core carries the terminal capability; the full TS surface (openTerminal
            // etc.) is a separate follow-on task.
            CoreEvent::TerminalOpened { id, cwd } => {
                json!({ "type": "terminalOpened", "id": id, "cwd": cwd })
            }
            CoreEvent::TerminalOutput { id, seq, bytes_b64 } => {
                json!({ "type": "terminalOutput", "id": id, "seq": seq, "bytesB64": bytes_b64 })
            }
            CoreEvent::TerminalExited { id, status } => {
                json!({ "type": "terminalExited", "id": id, "status": status })
            }
            // Campaign DAG scheduler (DES-CAMPAIGN-001). Additive tagged-JSON mappings — the studio
            // ignores unknown event types, so these never disturb existing consumers. The full campaign
            // binding surface (launchCampaign etc.) is a separate follow-on task.
            CoreEvent::CampaignLaunched { campaign } => {
                json!({ "type": "campaignLaunched", "campaign": campaign })
            }
            CoreEvent::CampaignNodeReady { campaign, node } => {
                json!({ "type": "campaignNodeReady", "campaign": campaign, "node": node })
            }
            CoreEvent::CampaignNodeStarted {
                campaign,
                node,
                run_id,
            } => {
                json!({ "type": "campaignNodeStarted", "campaign": campaign, "node": node, "runId": run_id })
            }
            CoreEvent::CampaignNodeAwaitingHuman {
                campaign,
                node,
                run_id,
                prompt,
            } => {
                json!({ "type": "campaignNodeAwaitingHuman", "campaign": campaign, "node": node, "runId": run_id, "prompt": prompt })
            }
            CoreEvent::CampaignNodeCompleted { campaign, node } => {
                json!({ "type": "campaignNodeCompleted", "campaign": campaign, "node": node })
            }
            CoreEvent::CampaignNodeFailed { campaign, node } => {
                json!({ "type": "campaignNodeFailed", "campaign": campaign, "node": node })
            }
            CoreEvent::CampaignNodeBlocked { campaign, node } => {
                json!({ "type": "campaignNodeBlocked", "campaign": campaign, "node": node })
            }
            CoreEvent::CampaignPaused { campaign } => {
                json!({ "type": "campaignPaused", "campaign": campaign })
            }
            CoreEvent::CampaignCompleted { campaign } => {
                json!({ "type": "campaignCompleted", "campaign": campaign })
            }
            CoreEvent::CampaignFailed { campaign } => {
                json!({ "type": "campaignFailed", "campaign": campaign })
            }
            CoreEvent::CampaignCancelled { campaign } => {
                json!({ "type": "campaignCancelled", "campaign": campaign })
            }
            // P1 observability events — worker failure + crash recovery.
            CoreEvent::StepFailed {
                session,
                ord,
                attempt,
                detail,
                failure_kind,
            } => json!({
                "type": "stepFailed",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "detail": detail,
                "failureKind": match failure_kind {
                    StepFailureKind::WorkerError => "workerError",
                    StepFailureKind::EnvironmentRefused => "environmentRefused",
                    StepFailureKind::SubstanceRejected => "substanceRejected",
                    StepFailureKind::TimedOut => "timedOut",
                },
            }),
            CoreEvent::WorkerStalled {
                session,
                ord,
                terminal_id,
                stalled_secs,
            } => json!({
                "type": "workerStalled",
                "session": session,
                "ord": ord,
                "terminalId": terminal_id,
                "stalledSecs": stalled_secs,
            }),
            CoreEvent::RunOrphaned {
                session,
                ord,
                detail,
            } => json!({
                "type": "runOrphaned",
                "session": session,
                "ord": ord,
                "detail": detail,
            }),
            CoreEvent::AssumptionRecorded {
                session,
                ord,
                kind,
                library,
                transform,
                known,
                detail,
            } => json!({
                "type": "assumptionRecorded",
                "session": session,
                "ord": ord,
                "kind": kind,
                "library": library,
                "transform": transform,
                "known": known,
                "detail": detail,
            }),
            CoreEvent::FailureTriaged {
                session,
                ord,
                decision,
                analysis,
            } => json!({
                "type": "failureTriaged",
                "session": session,
                "ord": ord,
                "decision": decision,
                "analysis": analysis,
            }),
            CoreEvent::CrashRecoveryRedrive {
                session,
                ord,
                attempt,
            } => json!({
                "type": "crashRecoveryRedrive",
                "session": session,
                "ord": ord,
                "attempt": attempt,
            }),
            CoreEvent::WorkerSessionStarted {
                session,
                terminal_id,
                cli_key,
            } => json!({
                "type": "workerSessionStarted",
                "session": session,
                "terminalId": terminal_id,
                "cliKey": cli_key,
            }),
            CoreEvent::AcpSessionStarted {
                session,
                cli_key,
                acp_session_id,
            } => json!({
                "type": "acpSessionStarted",
                "session": session,
                "cliKey": cli_key,
                "acpSessionId": acp_session_id,
            }),
            CoreEvent::AcpProcessRestarted {
                session,
                ord,
                attempt,
                cli_key,
                reason,
                ms,
            } => json!({
                "type": "acpProcessRestarted",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cliKey": cli_key,
                "reason": reason,
                "ms": ms,
            }),
            CoreEvent::AcpTurnSettled {
                session,
                ord,
                attempt,
                cli_key,
                quiet_secs,
                output_bytes,
            } => json!({
                "type": "acpTurnSettled",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cliKey": cli_key,
                "quietSecs": quiet_secs,
                "outputBytes": output_bytes,
            }),
            CoreEvent::AcpFallback {
                session,
                cli_key,
                reason,
                fallback_kind,
            } => json!({
                "type": "acpFallback",
                "session": session,
                "cliKey": cli_key,
                "reason": reason,
                "fallbackKind": fallback_kind,
            }),
            // P2 observability events — worker-lifecycle wave (EVT-003, EVT-004, EVT-007).
            CoreEvent::WorkerSessionReused {
                session,
                terminal_id,
                ord,
            } => json!({
                "type": "workerSessionReused",
                "session": session,
                "terminalId": terminal_id,
                "ord": ord,
            }),
            CoreEvent::WorkerSessionClosed {
                session,
                terminal_id,
                reason,
            } => json!({
                "type": "workerSessionClosed",
                "session": session,
                "terminalId": terminal_id,
                "reason": reason,
            }),
            CoreEvent::UnitContextInjected {
                session,
                ord,
                recipient_cli,
                prior_units,
            } => json!({
                "type": "unitContextInjected",
                "session": session,
                "ord": ord,
                "recipientCli": recipient_cli,
                "priorUnits": prior_units.iter().map(|c| json!({
                    "ord": c.ord,
                    "label": c.label,
                    "outputBytes": c.output_bytes,
                    "deliveredBytes": c.delivered_bytes,
                    "clipped": c.clipped,
                })).collect::<Vec<_>>(),
            }),
            // ── P2 governance-deep wave (EVT-008, EVT-009, EVT-010, EVT-011, EVT-016) ──────────
            CoreEvent::GovernanceHookFired {
                session,
                ord,
                attempt,
                tool_name,
                decision,
                denying_policy,
                fired_policies,
            } => json!({
                "type": "governanceHookFired",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "toolName": tool_name,
                "decision": decision,
                "denyingPolicy": denying_policy,
                "firedPolicies": fired_policies,
            }),
            CoreEvent::ValidationPinAttached {
                session,
                ord,
                pin,
                criterion,
            } => json!({
                "type": "validationPinAttached",
                "session": session,
                "ord": ord,
                "pin": pin,
                "criterion": criterion,
            }),
            CoreEvent::GateEscalated {
                session,
                ord,
                condition,
                verdict_summary,
                verdict_summary_trimmed,
                attempt,
                denial_source,
                def_gate,
                output_captured,
                restored,
                discarded,
                suggestion_ref,
            } => json!({
                "type": "gateEscalated",
                "session": session,
                "ord": ord,
                "condition": condition,
                "verdictSummary": verdict_summary,
                "verdictSummaryTrimmed": verdict_summary_trimmed,
                "attempt": attempt,
                "denialSource": denial_source,
                "defGate": def_gate,
                "outputCaptured": output_captured,
                "restored": restored,
                "discarded": discarded,
                "suggestionRef": suggestion_ref,
            }),
            CoreEvent::ToolExecutorDispatched {
                session,
                ord,
                cmd,
                workdir,
            } => json!({
                "type": "toolExecutorDispatched",
                "session": session,
                "ord": ord,
                "cmd": cmd,
                "workdir": workdir,
            }),
            CoreEvent::ToolExecutorKilled {
                session,
                ord,
                attempt,
                pid,
                reason,
                ran_ms,
            } => json!({
                "type": "toolExecutorKilled",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "pid": pid,
                "reason": reason,
                "ranMs": ran_ms,
            }),
            CoreEvent::GovernanceContextArmed {
                session,
                ord,
                attempt,
                path,
                db_path,
            } => json!({
                "type": "governanceContextArmed",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "path": path,
                "dbPath": db_path,
            }),
            CoreEvent::GovernanceUnenforced {
                session,
                ord,
                attempt,
                cli,
                reason,
            } => json!({
                "type": "governanceUnenforced",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "reason": reason,
            }),
            CoreEvent::SandboxUnenforced {
                session,
                ord,
                attempt,
                cli,
                level,
                reason,
            } => json!({
                "type": "sandboxUnenforced",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "level": level,
                "reason": reason,
            }),
            CoreEvent::SkillsSnapshotHanded {
                session,
                ord,
                attempt,
                path,
                cli,
                gen,
                content_hash,
                root,
                source,
                lever,
                skills,
            } => json!({
                "type": "skillsSnapshotHanded",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "path": path,
                "cli": cli,
                "gen": gen,
                "contentHash": content_hash,
                "root": root,
                "source": source,
                "lever": lever,
                "skills": skills,
            }),
            CoreEvent::EvaluatorMutatedWorktree {
                session,
                ord,
                attempt,
                cli,
                phase,
                before_tree,
                after_tree,
                head_moved,
                changed,
                restored,
                restore_error,
            } => json!({
                "type": "evaluatorMutatedWorktree",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "phase": phase,
                "beforeTree": before_tree,
                "afterTree": after_tree,
                "headMoved": head_moved,
                "changed": changed.iter().map(changed_path_json).collect::<Vec<_>>(),
                "restored": restored,
                "restoreError": restore_error,
            }),
            CoreEvent::WorktreeRestored {
                session,
                ord,
                attempt,
                cli,
                phase,
                tree,
                head,
                discarded,
                suggestion_ref,
            } => json!({
                "type": "worktreeRestored",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "phase": phase,
                "tree": tree,
                "head": head,
                "discarded": discarded.iter().map(changed_path_json).collect::<Vec<_>>(),
                "suggestionRef": suggestion_ref,
            }),
            CoreEvent::DeliverLiftEvaluated {
                session,
                ord,
                attempt,
                outcome,
                base_ref,
                base_before,
                base_after,
                tree_before,
                tree_after,
                conflicts,
                note,
                assurance,
            } => json!({
                "type": "deliverLiftEvaluated",
                "assurance": assurance,
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "outcome": outcome,
                "baseRef": base_ref,
                "baseBefore": base_before,
                "baseAfter": base_after,
                "treeBefore": tree_before,
                "treeAfter": tree_after,
                "conflicts": conflicts,
                "note": note,
            }),
            CoreEvent::EvaluatorToolCallDenied {
                session,
                ord,
                attempt,
                cli,
                carrier,
                tool,
                kind,
                path,
                role,
                posture,
                reason,
            } => json!({
                "type": "evaluatorToolCallDenied",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "carrier": carrier,
                "tool": tool,
                "kind": kind,
                "path": path,
                "role": role,
                "posture": posture,
                "reason": reason,
            }),
            CoreEvent::WorkerToolCallDenied {
                session,
                ord,
                attempt,
                cli,
                carrier,
                role,
                tool,
                command,
                reason,
                remedy,
            } => json!({
                "type": "workerToolCallDenied",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "cli": cli,
                "carrier": carrier,
                "role": role,
                "tool": tool,
                "command": command,
                "reason": reason,
                "remedy": remedy,
            }),
            CoreEvent::GitIdentityMissing {
                session,
                roles,
                remedy,
            } => json!({
                "type": "gitIdentityMissing",
                "session": session,
                "roles": roles,
                "remedy": remedy,
            }),
            CoreEvent::SandboxPosture {
                session,
                ord,
                cli,
                posture,
                reason,
            } => json!({
                "type": "sandboxPosture",
                "session": session,
                "ord": ord,
                "cli": cli,
                "posture": posture,
                "reason": reason,
            }),
            CoreEvent::WorktreeRetained {
                session,
                path,
                reason,
            } => json!({
                "type": "worktreeRetained",
                "session": session,
                "path": path,
                "reason": reason,
            }),
            CoreEvent::QeAcceptanceDecided { session, ord, qe } => json!({
                "type": "qeAcceptanceDecided",
                "session": session,
                "ord": ord,
                "qe": qe,
            }),
            CoreEvent::RunBaseResolved {
                session,
                base_ref,
                base_commit,
                local_head,
                behind,
                fetched,
                lifted,
                note,
                run_branch,
            } => json!({
                "type": "runBaseResolved",
                "session": session,
                "baseRef": base_ref,
                "baseCommit": base_commit,
                "localHead": local_head,
                "behind": behind,
                "fetched": fetched,
                "lifted": lifted,
                "note": note,
                "runBranch": run_branch,
            }),
            CoreEvent::RepoChecksEvaluated {
                session,
                ord,
                attempt,
                passed,
                criterion,
                checks,
                skipped,
                sandbox_level,
                sandbox_error,
                detect_error,
                outcome,
                floor,
                claim,
                env,
                changed,
                changed_truncated,
                reused_from,
                floor_runner,
            } => {
                let mut v = json!({
                "type": "repoChecksEvaluated",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "passed": passed,
                "criterion": criterion,
                "checks": checks.iter().map(check_run_json).collect::<Vec<_>>(),
                "skipped": skipped,
                "sandboxLevel": sandbox_level,
                "sandboxError": sandbox_error,
                "detectError": detect_error,
                "outcome": outcome,
                "floor": floor,
                "claim": claim.as_ref().map(claim_check_json),
                "env": env.as_ref().map(floor_env_json),
                });
                // (TR-W1b) Absent when the tree did not change, so an older frame and a no-change
                // frame read the same.
                if !changed.is_empty() {
                    v["changed"] = json!(changed.iter().map(changed_path_json).collect::<Vec<_>>());
                    v["changedTruncated"] = json!(changed_truncated);
                }
                // (crew#1180) Absent when nothing was reused, so a fresh floor's frame reads as
                // before the field.
                if let Some(r) = reused_from {
                    v["reusedFrom"] = serde_json::to_value(r).unwrap_or(serde_json::Value::Null);
                }
                // (DES-FLOOR-CONTAINER) Absent on a frame from before the field.
                if let Some(r) = floor_runner {
                    v["floorRunner"] = serde_json::to_value(r).unwrap_or(serde_json::Value::Null);
                }
                v
            }
            CoreEvent::FloorRecheck {
                session,
                ord,
                attempt,
                reason,
                tree,
                previous_outcome,
                outcome,
                passed,
            } => json!({
                "type": "floorRecheck",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "reason": reason,
                "tree": tree,
                "previousOutcome": previous_outcome,
                "outcome": outcome,
                "passed": passed,
            }),
            CoreEvent::FloorResumed {
                session,
                ord,
                attempt,
                from_attempt,
                tree,
                reused,
                restarted,
            } => json!({
                "type": "floorResumed",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "fromAttempt": from_attempt,
                "tree": tree,
                "reused": reused,
                "restarted": restarted,
            }),
            CoreEvent::JudgeRerunRequested {
                session,
                ord,
                attempt,
                from_attempt,
                seats,
                skips,
                previous_reason,
                by,
            } => json!({
                "type": "judgeRerunRequested",
                "skips": skips,
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "fromAttempt": from_attempt,
                "seats": seats,
                "previousReason": previous_reason,
                "by": by,
            }),
            // P2 decisions-full wave (EVT-001, EVT-012, EVT-013).
            CoreEvent::WorkflowSelected {
                session,
                workflow_id,
                unit_count,
            } => json!({
                "type": "workflowSelected",
                "session": session,
                "workflowId": workflow_id,
                "unitCount": unit_count,
            }),
            CoreEvent::UnitReworkAmended {
                session,
                ord,
                amendment,
                updated_description,
                scope,
            } => json!({
                "type": "unitReworkAmended",
                "session": session,
                "ord": ord,
                "amendment": amendment,
                "updatedDescription": updated_description,
                "scope": scope,
            }),
            CoreEvent::StepRepeated {
                session,
                ord,
                from_ord,
                pass,
                line,
            } => json!({
                "type": "stepRepeated",
                "session": session,
                "ord": ord,
                "fromOrd": from_ord,
                "pass": pass,
                "line": line,
            }),
            CoreEvent::IntentAmended {
                session,
                ord,
                amendment,
                at,
            } => json!({
                "type": "intentAmended",
                "session": session,
                "ord": ord,
                "amendment": amendment,
                "at": at,
            }),
            CoreEvent::UnitOutputCaptured {
                session,
                ord,
                attempt,
                output_bytes,
                step_status,
                governed,
            } => json!({
                "type": "unitOutputCaptured",
                "session": session,
                "ord": ord,
                "attempt": attempt,
                "outputBytes": output_bytes,
                "stepStatus": step_status,
                "governed": governed,
            }),
            // This mapping used to live in the napi crate, OUTSIDE the defining one, where
            // `#[non_exhaustive]` forced a `_` arm and an unmapped variant surfaced as a benign
            // `{"type":"unknown"}` frame. In here that arm is dead code and has been removed: a new
            // variant without an arm is a BUILD failure, not a silent hole in the audit trail.
            CoreEvent::ChatSessionReady { chat, cli_key } => {
                json!({ "type": "chatSessionReady", "chat": chat, "cliKey": cli_key })
            }
            CoreEvent::ChatSessionFailed {
                chat,
                cli_key,
                reason,
            } => {
                json!({ "type": "chatSessionFailed", "chat": chat, "cliKey": cli_key, "reason": reason })
            }
            CoreEvent::ChatDelta {
                chat,
                cli_key,
                text,
            } => {
                json!({ "type": "chatDelta", "chat": chat, "cliKey": cli_key, "text": text })
            }
            CoreEvent::ChatReply {
                chat,
                cli_key,
                text,
                ok,
                usage,
            } => {
                json!({
                    "type": "chatReply", "chat": chat, "cliKey": cli_key, "text": text, "ok": ok,
                    // DES-L5: `null` when the bridge reported no usage — never a fabricated zero.
                    "usage": usage.as_ref().map(|u| json!({
                        "inputTokens": u.input_tokens,
                        "outputTokens": u.output_tokens,
                        "cacheReadTokens": u.cache_read_tokens,
                        "cacheCreationTokens": u.cache_creation_tokens,
                        "costUsd": u.cost_usd,
                    })),
                })
            }
            CoreEvent::ChatClosed { chat, reason } => {
                json!({ "type": "chatClosed", "chat": chat, "reason": reason })
            }
            // ACP elicitation (DES-002). `options` and `propType` are ALWAYS explicit in the wire
            // JSON — `null` not absent — so crew's ElicitationCache parser has a stable contract.
            CoreEvent::ElicitationCreated {
                session,
                epoch,
                elicitation_id,
                message,
                options,
                prop_type,
                recommended,
                source,
                ord,
                attempt,
                seat,
                multi,
            } => {
                let mut v = json!({
                    "type": "elicitationCreated",
                    "session": session,
                    "epoch": epoch,
                    "elicitationId": elicitation_id,
                    "message": message,
                    "options": options,   // serde_json renders Some(v) → v, None → null
                    "propType": prop_type,
                });
                // (C3) Optional, unlike `options`: absent means "nothing preselected".
                if let Some(i) = recommended {
                    v["recommended"] = json!(i);
                }
                if let Some(source) = source {
                    v["source"] = json!(source);
                }
                if let Some(ord) = ord {
                    v["ord"] = json!(ord);
                }
                if let Some(attempt) = attempt {
                    v["attempt"] = json!(attempt);
                }
                if let Some(seat) = seat {
                    v["seat"] = json!(seat);
                }
                if let Some(multi) = multi {
                    v["multi"] = json!(multi);
                }
                v
            }
            CoreEvent::ElicitationResolved {
                session,
                elicitation_id,
                action,
                reason,
                answer,
                held_ms,
            } => {
                let mut v = json!({
                    "type": "elicitationResolved",
                    "session": session,
                    "elicitationId": elicitation_id,
                    "action": action,
                    "reason": reason,
                });
                if let Some(answer) = answer {
                    v["answer"] = json!(answer);
                }
                if let Some(held_ms) = held_ms {
                    v["heldMs"] = json!(held_ms);
                }
                v
            }
        };
        // Operator terminal sessions carry their own shell bytes, not seat-authored prose.
        if !matches!(
            self,
            CoreEvent::TerminalOpened { .. }
                | CoreEvent::TerminalOutput { .. }
                | CoreEvent::TerminalExited { .. }
        ) {
            crate::tool_activity::redact_json_except(&mut value, EVENT_DATA_KEYS);
            // These fields carry Markdown and source excerpts. Match credentials with the
            // same redactor, preserving source line breaks only when nothing was cut.
            match self {
                CoreEvent::UnitReworkAmended {
                    amendment,
                    updated_description,
                    ..
                } => {
                    value["amendment"] = json!(crate::tool_activity::redact_evidence(amendment));
                    value["updatedDescription"] =
                        json!(crate::tool_activity::redact_evidence(updated_description));
                }
                CoreEvent::CliOutputDelta { chunk, .. } => {
                    value["chunk"] = json!(crate::tool_activity::redact_evidence(chunk));
                }
                CoreEvent::UnitOutputDelta { text, .. } => {
                    value["text"] = json!(crate::tool_activity::redact_evidence(text));
                }
                _ => {}
            }
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_data_keys_pass_byte_identical_and_prose_beside_them_is_cut() {
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        // Looks like a key by the prefix rules, but is a branch the client looks up.
        let branch = format!("feature/{}-{}", "sk", "implement-authentication-flow");
        assert_ne!(
            crate::tool_activity::redact(&branch),
            branch,
            "fixture must be cut by redact"
        );
        let ev = CoreEvent::RunBaseResolved {
            session: "s".into(),
            base_ref: Some(branch.clone()),
            base_commit: "abc".into(),
            local_head: "def".into(),
            behind: 0,
            fetched: false,
            lifted: false,
            note: Some(format!("see {token}")),
            run_branch: branch.clone(),
        }
        .to_json();
        assert_eq!(ev["baseRef"], branch);
        assert_eq!(ev["runBranch"], branch);
        assert_eq!(ev["note"], "see ***");
    }

    #[test]
    fn seat_prose_is_redacted_on_the_event_wire() {
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let text = format!("I used {token} to push");
        let triage = CoreEvent::FailureTriaged {
            session: "s".into(),
            ord: 1,
            decision: "fail".into(),
            analysis: text.clone(),
        }
        .to_json();
        assert_eq!(triage["analysis"], "I used *** to push");
        assert!(!triage.to_string().contains(&token));

        let delta = CoreEvent::CliOutputDelta {
            session: "s".into(),
            ord: 1,
            chunk: text,
        }
        .to_json();
        assert_eq!(delta["chunk"], "I used *** to push");
        assert!(!delta.to_string().contains(&token));
    }

    #[test]
    fn evidence_events_preserve_source_lines_without_exposing_credentials() {
        let example = "#define EXAMPLE(x) \\\n    ((x) + 1)\n";
        let credential = "NAME_TOKEN=\\\nSyntheticValue12345";
        let event = CoreEvent::UnitReworkAmended {
            session: "s".into(),
            ord: 1,
            amendment: example.into(),
            updated_description: credential.into(),
            scope: "request_changes".into(),
        }
        .to_json();
        assert_eq!(event["amendment"], example);
        assert_eq!(
            event["updatedDescription"],
            crate::tool_activity::redact(credential)
        );
        let delta = CoreEvent::UnitOutputDelta {
            session: "s".into(),
            ord: 1,
            attempt: 2,
            text: example.into(),
        }
        .to_json();
        assert_eq!(delta["text"], example);
    }

    #[test]
    fn event_redaction_reaches_strings_in_arrays() {
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let event = CoreEvent::ElicitationCreated {
            session: "s".into(),
            epoch: 1,
            elicitation_id: "e".into(),
            message: "Choose".into(),
            options: Some(vec![format!("Use {token}"), "Keep going".into()]),
            prop_type: Some("string".into()),
            recommended: Some(1),
            source: None,
            ord: None,
            attempt: None,
            seat: None,
            multi: None,
        }
        .to_json();
        assert_eq!(event["options"][0], "Use ***");
        assert_eq!(event["options"][1], "Keep going");
        assert!(!event.to_string().contains(&token));
    }

    #[test]
    fn ordinary_event_prose_is_byte_identical() {
        let prose = "  Reviewed café.\r\n\tKeep  both spaces.\n";
        let actual = CoreEvent::FailureTriaged {
            session: "s".into(),
            ord: 1,
            decision: "fail".into(),
            analysis: prose.into(),
        }
        .to_json();
        let expected = serde_json::json!({
            "type": "failureTriaged", "session": "s", "ord": 1,
            "decision": "fail", "analysis": prose,
        });
        assert_eq!(
            actual["analysis"].as_str().unwrap().as_bytes(),
            prose.as_bytes()
        );
        assert_eq!(
            actual.to_string().as_bytes(),
            expected.to_string().as_bytes()
        );
    }

    #[test]
    fn operator_terminal_events_are_not_redacted() {
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let output = CoreEvent::TerminalOutput {
            id: token.clone(),
            seq: 1,
            bytes_b64: token.clone(),
        }
        .to_json();
        assert_eq!(
            output,
            serde_json::json!({
                "type": "terminalOutput", "id": token, "seq": 1, "bytesB64": token,
            })
        );
        assert_eq!(
            CoreEvent::TerminalOpened {
                id: "t".into(),
                cwd: token.clone(),
            }
            .to_json()["cwd"],
            token
        );
        assert_eq!(
            CoreEvent::TerminalExited {
                id: token.clone(),
                status: Some(0),
            }
            .to_json()["id"],
            token
        );
    }

    /// core#759: a `team_dispute` pause names its three answers (and recommends sending the
    /// finding back) on the wire; every other gate kind carries no `choices` key at all — a
    /// `null` there would read as a free-text gate to the studio.
    #[test]
    fn a_team_dispute_pause_names_its_answers_and_no_other_gate_does_759() {
        let frame = |kind: &str| {
            CoreEvent::AwaitingHuman {
                session: "s".into(),
                ord: 6,
                reviewing_ord: Some(6),
                prompt: "p".into(),
                gate_kind: kind.into(),
                finding_ids: if kind == "team_dispute" {
                    vec!["F-1".into(), "F-2".into()]
                } else {
                    Vec::new()
                },
                consent: None,
                repeat: None,
                gate_seq: 0,
            }
            .to_json()
        };
        let j = frame("team_dispute");
        assert_eq!(
            j["choices"],
            serde_json::json!(["approve", "request_changes", "reject"])
        );
        assert_eq!(j["recommended"], 1);
        assert_eq!(j["findingIds"], serde_json::json!(["F-1", "F-2"]));
        for kind in [
            "def",
            "escalation",
            "deliver",
            "team_transport",
            "plan_approval",
        ] {
            let j = frame(kind);
            assert!(
                j.get("choices").is_none()
                    && j.get("recommended").is_none()
                    && j.get("findingIds").is_none(),
                "{kind}: {j}"
            );
        }
    }

    /// wicked-core#1702: the event serializer preserves the refusal and omits an absent one.
    #[test]
    fn the_gate_wire_carries_an_optional_boundary_refusal() {
        let mut denial = crate::domain::UnitDenial::new("input_governance", "denied");
        assert!(denial_json(&denial).get("refused").is_none());
        denial.refused = Some(crate::domain::RefusedCall {
            evaluator: "wicked-governance-boundary".into(),
            rule: "engine:filesystem-boundary-write".into(),
            tool: Some("Bash".into()),
            command: Some("cd /outside && touch x".into()),
            reason: "outside the boundary".into(),
            path: Some("/outside".into()),
            access: Some("write".into()),
        });
        let json = denial_json(&denial);
        assert_eq!(json["refused"]["path"], "/outside");
        assert_eq!(json["refused"]["access"], "write");
        assert_eq!(json["refused"]["rule"], "engine:filesystem-boundary-write");
    }

    /// TR-W1b: `repoChecksEvaluated.changed` / `changedTruncated` ride the wire only when the
    /// creator's tree changed — a no-change frame is byte-identical to one from before the field.
    #[test]
    fn repo_checks_changed_paths_are_on_the_wire_only_when_the_tree_changed() {
        let frame = |changed: Vec<crate::worktree_guard::ChangedPath>, cut: bool| {
            CoreEvent::RepoChecksEvaluated {
                session: "s".into(),
                ord: 2,
                attempt: 0,
                passed: true,
                criterion: "c".into(),
                checks: Vec::new(),
                skipped: Vec::new(),
                sandbox_level: "sandboxed".into(),
                sandbox_error: None,
                detect_error: None,
                outcome: "passed".into(),
                floor: "creator".into(),
                claim: None,
                env: None,
                changed,
                changed_truncated: cut,
                reused_from: None,
                floor_runner: None,
            }
            .to_json()
        };
        let none = frame(Vec::new(), false);
        assert!(none.get("changed").is_none() && none.get("changedTruncated").is_none());
        let some = frame(
            vec![crate::worktree_guard::ChangedPath {
                status: "M".into(),
                path: "src/a.rs".into(),
            }],
            true,
        );
        assert_eq!(
            some["changed"],
            serde_json::json!([{"status": "M", "path": "src/a.rs"}])
        );
        assert_eq!(some["changedTruncated"], true);
    }

    /// TR-W2: `governanceHookFired.firedPolicies` is always on the wire — `[]` when nothing fired —
    /// so a consumer can tell an engine that reports fired rules from one that predates the field.
    #[test]
    fn governance_hook_fired_always_carries_its_fired_policies() {
        let frame = |fired: Vec<String>| {
            CoreEvent::GovernanceHookFired {
                session: "s".into(),
                ord: 1,
                attempt: 0,
                tool_name: "Bash".into(),
                decision: "allow".into(),
                denying_policy: None,
                fired_policies: fired,
            }
            .to_json()
        };
        assert_eq!(frame(Vec::new())["firedPolicies"], serde_json::json!([]));
        assert_eq!(
            frame(vec!["OPS-WATCH-002".into()])["firedPolicies"],
            serde_json::json!(["OPS-WATCH-002"])
        );
    }

    /// C3: `recommended` rides the elicitation frame only when the producer named one;
    /// `options`/`propType` stay explicit nulls.
    #[test]
    fn elicitation_recommended_is_on_the_wire_only_when_set() {
        let frame = |recommended: Option<u32>| {
            CoreEvent::ElicitationCreated {
                session: "s".into(),
                epoch: 1,
                elicitation_id: "e".into(),
                message: "pick".into(),
                options: Some(vec!["a".into(), "b".into()]),
                prop_type: Some("string".into()),
                recommended,
                source: None,
                ord: None,
                attempt: None,
                seat: None,
                multi: None,
            }
            .to_json()
        };
        assert!(frame(None).get("recommended").is_none());
        assert_eq!(frame(Some(1))["recommended"], 1);
        assert_eq!(frame(Some(1))["options"], serde_json::json!(["a", "b"]));
    }

    #[test]
    fn ask_legacy_elicitation_json_is_byte_identical_without_additive_fields() {
        let created = CoreEvent::ElicitationCreated {
            session: "s".into(),
            epoch: 1,
            elicitation_id: "e".into(),
            message: "pick".into(),
            options: None,
            prop_type: None,
            recommended: None,
            source: None,
            ord: None,
            attempt: None,
            seat: None,
            multi: None,
        }
        .to_json();
        assert_eq!(
            created.to_string(),
            r#"{"elicitationId":"e","epoch":1,"message":"pick","options":null,"propType":null,"session":"s","type":"elicitationCreated"}"#
        );
        let resolved = CoreEvent::ElicitationResolved {
            session: "s".into(),
            elicitation_id: "e".into(),
            action: "cancel".into(),
            reason: "teardown".into(),
            answer: None,
            held_ms: None,
        }
        .to_json();
        assert_eq!(
            resolved.to_string(),
            r#"{"action":"cancel","elicitationId":"e","reason":"teardown","session":"s","type":"elicitationResolved"}"#
        );
    }

    /// The throttled live-output frame: camelCase tag `unitOutputDelta`, and `attempt` MUST ride
    /// alongside `session`/`ord`/`text` — it is what lets a consumer discard a superseded
    /// attempt's output after a re-dispatch. Mutation: drop any key from the to_json arm and the
    /// corresponding assertion fails.
    #[test]
    fn unit_output_delta_to_json_carries_the_attempt() {
        let ev = CoreEvent::UnitOutputDelta {
            session: "run-1".into(),
            ord: 2,
            attempt: 1,
            text: "coalesced output".into(),
        };
        let j = ev.to_json();
        assert_eq!(j["type"], "unitOutputDelta");
        assert_eq!(j["session"], "run-1");
        assert_eq!(j["ord"], 2);
        assert_eq!(j["attempt"], 1);
        assert_eq!(j["text"], "coalesced output");
    }

    /// core#401: `unitDistributed` carries `seatConstraint` — WHY the candidate seats were narrowed
    /// before the council voted — as an ADDITIVE key, emitted unconditionally (`null` when every
    /// roster seat was a candidate, the `degradedReason` rule) beside the routing fields, which
    /// read exactly as before. Mutation: drop the key from the to_json arm and the first assertion
    /// fails; make it skip-if-none and the second does.
    #[test]
    fn unit_distributed_to_json_carries_the_seat_constraint_additively() {
        let ev = |seat_constraint: Option<&str>| CoreEvent::UnitDistributed {
            session: "run-1".into(),
            ord: 2,
            cli: "claude".into(),
            routing_method: "council".into(),
            agreement_pct: Some(100),
            returned: Some(1),
            seated: Some(1),
            dissent: Some(0),
            degraded_reason: None,
            seat_constraint: seat_constraint.map(str::to_string),
            distinctness_fallback: None,
            pool: None,
        };
        let j = ev(Some(
            "the skills snapshot marks wicked-garden-repo-learn as portable: false",
        ))
        .to_json();
        assert_eq!(j["type"], "unitDistributed");
        assert_eq!(j["cli"], "claude");
        assert_eq!(j["routingMethod"], "council");
        assert_eq!(j["agreementPct"], 100);
        assert_eq!(
            j["seatConstraint"],
            "the skills snapshot marks wicked-garden-repo-learn as portable: false"
        );
        let j = ev(None).to_json();
        assert!(
            j.as_object().unwrap().contains_key("seatConstraint"),
            "emitted unconditionally: {j}"
        );
        assert!(j["seatConstraint"].is_null(), "{j}");
    }

    /// core#461: `unitDistributed` carries `distinctnessFallback` — the evaluator≠creator fallback
    /// as a FIELD (`"creator_seat"` when a review/test unit stays on a builder seat because no
    /// distinct eligible seat admits it) — additively and unconditionally (`null` otherwise), the
    /// `seatConstraint` rule. Mutation: drop the key from the to_json arm and the first assertion
    /// fails; make it skip-if-none and the second does.
    #[test]
    fn unit_distributed_to_json_carries_the_distinctness_fallback_additively() {
        let ev = |fallback: Option<&str>| CoreEvent::UnitDistributed {
            session: "run-1".into(),
            ord: 2,
            cli: "claude".into(),
            routing_method: "council".into(),
            agreement_pct: Some(100),
            returned: Some(1),
            seated: Some(1),
            dissent: Some(0),
            degraded_reason: None,
            seat_constraint: None,
            distinctness_fallback: fallback.map(str::to_string),
            pool: None,
        };
        let j = ev(Some("creator_seat")).to_json();
        assert_eq!(j["type"], "unitDistributed");
        assert_eq!(j["distinctnessFallback"], "creator_seat");
        assert_eq!(
            j["routingMethod"], "council",
            "the routing fields read as before"
        );
        // (core#591) The SECOND value rides the same field verbatim — a consumer keys on the
        // token, so it must reach the wire unmapped, not folded into the first one.
        let j = ev(Some(
            crate::distribute::DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE,
        ))
        .to_json();
        assert_eq!(j["distinctnessFallback"], "same_cli_instance");
        let j = ev(None).to_json();
        assert!(
            j.as_object().unwrap().contains_key("distinctnessFallback"),
            "emitted unconditionally: {j}"
        );
        assert!(j["distinctnessFallback"].is_null(), "{j}");
        // (core#810) `pool` is emitted unconditionally too: null for a pool of 1 …
        assert!(
            j.as_object().unwrap().contains_key("pool") && j["pool"].is_null(),
            "{j}"
        );
        // … and the fill, shortfall included, as camelCase-free plain keys when one was asked.
        let mut short = ev(None);
        if let CoreEvent::UnitDistributed { pool, .. } = &mut short {
            *pool = Some(crate::domain::PoolSeating {
                requested: 3,
                seated: 2,
                monitors: vec!["claude#2".into()],
                missing: vec!["codex".into()],
                shortfall: Some("pool 3, seated 2".into()),
            });
        }
        assert_eq!(
            short.to_json()["pool"],
            serde_json::json!({"requested": 3, "seated": 2, "monitors": ["claude#2"],
                "missing": ["codex"], "shortfall": "pool 3, seated 2"})
        );
    }

    /// F-031: `councilSeatFailed` carries the seat's stdout TAIL and the classified `reason`
    /// (`not_logged_in`) beside the stderr/detail it already carried, both emitted unconditionally
    /// (`reason` is `null` when unclassified). Mutation: drop either key from the to_json arm and
    /// the corresponding assertion fails.
    #[test]
    fn council_seat_failed_to_json_carries_stdout_and_the_classified_reason() {
        let ev = |reason: Option<&str>| CoreEvent::CouncilSeatFailed {
            session: "run-1".into(),
            ord: 2,
            round: 1,
            cli: "claude".into(),
            kind: "non_zero_exit".into(),
            exit_code: Some(1),
            stderr: String::new(),
            stdout: "Not logged in · Please run /login".into(),
            detail: String::new(),
            reason: reason.map(str::to_string),
            latency_ms: 2100,
        };
        let j = ev(Some("not_logged_in")).to_json();
        assert_eq!(j["type"], "councilSeatFailed");
        assert_eq!(j["cli"], "claude");
        assert_eq!(j["kind"], "non_zero_exit");
        assert_eq!(j["exitCode"], 1);
        assert_eq!(j["stdout"], "Not logged in · Please run /login");
        assert_eq!(j["reason"], "not_logged_in");
        let j = ev(None).to_json();
        assert!(
            j.as_object().unwrap().contains_key("reason"),
            "emitted unconditionally: {j}"
        );
        assert!(j["reason"].is_null(), "{j}");
    }

    /// DES-L1 PR-1C: `unitReworkAmended.scope` renders WHICH arm landed the amendment — `cursor`
    /// (today's approve), `creator` (`amendScope: creator`), `request_changes` (the rewound
    /// creator) — beside the ord it landed on, so a skin can say "steer landed on fix (creator)"
    /// and a consumer can tell an intake steer from a rework without diffing descriptions.
    #[test]
    fn unit_rework_amended_to_json_names_the_scope() {
        for scope in ["cursor", "creator", "request_changes"] {
            let j = CoreEvent::UnitReworkAmended {
                session: "run-1".into(),
                ord: 3,
                amendment: "Implement X".into(),
                updated_description: "fix the bug (operator amendment: Implement X)".into(),
                scope: scope.into(),
            }
            .to_json();
            assert_eq!(j["type"], "unitReworkAmended");
            assert_eq!(j["ord"], 3);
            assert_eq!(j["scope"], scope);
            assert_eq!(j["amendment"], "Implement X");
            assert_eq!(
                j["updatedDescription"],
                "fix the bug (operator amendment: Implement X)"
            );
        }
    }

    /// `floorRecheck` carries both results of an operator retry's re-run on one tree — the
    /// replaced outcome and the fresh one — with the reason and the tree, every key present.
    #[test]
    fn floor_recheck_to_json_carries_both_results_and_the_reason() {
        let j = CoreEvent::FloorRecheck {
            session: "run-1".into(),
            ord: 5,
            attempt: 3,
            reason: crate::repo_checks::RECHECK_OPERATOR_RETRY.into(),
            tree: Some("abc123".into()),
            previous_outcome: "failed".into(),
            outcome: "passed".into(),
            passed: true,
        }
        .to_json();
        assert_eq!(j["type"], "floorRecheck");
        assert_eq!(j["session"], "run-1");
        assert_eq!(j["ord"], 5);
        assert_eq!(j["attempt"], 3);
        assert_eq!(j["reason"], "operator retry");
        assert_eq!(j["tree"], "abc123");
        assert_eq!(j["previousOutcome"], "failed");
        assert_eq!(j["outcome"], "passed");
        assert_eq!(j["passed"], true);
    }

    /// `floorResumed` names the interrupted attempt, the tree and the reused checks.
    #[test]
    fn floor_resumed_to_json_names_the_interrupted_attempt_and_the_reused_checks() {
        let j = CoreEvent::FloorResumed {
            session: "run-1".into(),
            ord: 6,
            attempt: 9,
            from_attempt: 8,
            tree: Some("abc123".into()),
            reused: vec!["fmt".into(), "typecheck".into()],
            restarted: None,
        }
        .to_json();
        assert_eq!(j["type"], "floorResumed");
        assert_eq!(j["ord"], 6);
        assert_eq!(j["attempt"], 9);
        assert_eq!(j["fromAttempt"], 8);
        assert_eq!(j["tree"], "abc123");
        assert_eq!(j["reused"], serde_json::json!(["fmt", "typecheck"]));
        assert!(j["restarted"].is_null());
    }

    /// (core#1038) Refusals carry both the open row and the stale expectation; nullable
    /// ords stay explicit on the wire so a closed gate cannot look like the expected one.
    #[test]
    fn gate_answer_refused_to_json_carries_every_key() {
        for ord in [Some(2), None] {
            let j = CoreEvent::GateAnswerRefused {
                session: "r".into(),
                ord,
                expected_ord: Some(1),
                expected_plan_rev: None,
                reason: "gate_changed: stale unit".into(),
                by: "mike".into(),
            }
            .to_json();
            assert_eq!(
                j,
                serde_json::json!({
                    "type": "gateAnswerRefused", "session": "r", "ord": ord,
                    "expectedOrd": 1, "expectedPlanRev": null,
                    "reason": "gate_changed: stale unit", "by": "mike",
                })
            );
        }
    }

    /// `judgeRerunRequested` names the attempt that re-judges, the attempt whose output it reads,
    /// the eligible seats and who asked — every key present.
    #[test]
    fn judge_rerun_requested_to_json_carries_every_key() {
        let j = CoreEvent::JudgeRerunRequested {
            session: "run-1".into(),
            ord: 4,
            attempt: 3,
            from_attempt: 2,
            seats: vec!["pi".into(), "copilot".into()],
            previous_reason: "every eligible judge seat failed".into(),
            by: "operator".into(),
            skips: vec![RerunSkip {
                rule_id: "R1".into(),
                reason: "binary fixture".into(),
                by: "operator".into(),
                evidence_key: "ek-R1".into(),
                instruction: None,
            }],
        }
        .to_json();
        assert_eq!(j["type"], "judgeRerunRequested");
        assert_eq!(j["session"], "run-1");
        assert_eq!(j["ord"], 4);
        assert_eq!(j["attempt"], 3);
        assert_eq!(j["fromAttempt"], 2);
        assert_eq!(j["seats"], serde_json::json!(["pi", "copilot"]));
        assert_eq!(j["previousReason"], "every eligible judge seat failed");
        assert_eq!(j["by"], "operator");
        assert_eq!(j["skips"][0]["ruleId"], "R1");
        assert_eq!(j["skips"][0]["reason"], "binary fixture");
        assert_eq!(j["skips"][0]["by"], "operator");
        assert_eq!(j["skips"][0]["evidenceKey"], "ek-R1");
        assert!(j["skips"][0]
            .as_object()
            .unwrap()
            .contains_key("instruction"));
        assert!(j["skips"][0]["instruction"].is_null());
    }

    /// core#431 (F-3R2-007): `gateEvaluated` names the judge — `judgeCli` + `judgeDistinct` ride
    /// beside the verdict, emitted unconditionally (`null` when no judge ran), so evaluator ≠
    /// creator is auditable from the event stream. Mutation: drop either key from the to_json arm
    /// and the corresponding assertion fails; make either skip-if-none and the null case does.
    #[test]
    fn gate_evaluated_to_json_names_the_judge_additively() {
        let ev = |judge: Option<(&str, bool)>| CoreEvent::GateEvaluated {
            session: "run-1".into(),
            ord: 4,
            criterion: Some("c".into()),
            has_deterministic_floor: true,
            deterministic_pass: true,
            agent_verdict: judge.map(|_| "pass".to_string()),
            agent_reasoning: None,
            evaluator_pass: None,
            evaluator_policies: vec![],
            denial_reason: None,
            denial: None,
            combined: true,
            judge_cli: judge.map(|(k, _)| k.to_string()),
            judge_distinct: judge.map(|(_, d)| d),
            ungated: false,
            ungated_reason: None,
            floor_note: None,
            judge_skipped_reason: None,
            evaluator_verdict: None,
            assurance: Default::default(),
        };
        let j = ev(Some(("codex", true))).to_json();
        assert_eq!(j["type"], "gateEvaluated");
        assert_eq!(j["judgeCli"], "codex");
        assert_eq!(j["judgeDistinct"], true);
        let j = ev(None).to_json();
        let obj = j.as_object().unwrap();
        // (DES-L1 PR-1A) `evaluatorVerdict` is emitted unconditionally — `null` when the layer did
        // not read the unit — so a consumer can key on its presence, never on a missing key.
        assert!(
            obj.contains_key("evaluatorVerdict") && obj["evaluatorVerdict"].is_null(),
            "{j}"
        );
        assert!(
            obj.contains_key("judgeCli") && obj.contains_key("judgeDistinct"),
            "{j}"
        );
        assert!(
            j["judgeCli"].is_null() && j["judgeDistinct"].is_null(),
            "{j}"
        );
    }

    /// core#468: `unitDispatched` carries the base skill directive as `baseSkill: {name, role}`,
    /// and `null` — the key present — when the run declares none. Mutation: drop `baseSkill`
    /// from the arm and both blocks fail.
    #[test]
    fn unit_dispatched_carries_the_base_skill_or_null() {
        let j = CoreEvent::UnitDispatched {
            session: "run-1".into(),
            ord: 4,
            attempt: 1,
            base_skill: Some(BaseSkill {
                name: "wicked-garden-governed-worker".into(),
                role: "evaluator".into(),
                handed: true,
            }),
        }
        .to_json();
        assert_eq!(j["type"], "unitDispatched");
        assert_eq!(j["attempt"], 1);
        assert_eq!(j["baseSkill"]["name"], "wicked-garden-governed-worker");
        assert_eq!(j["baseSkill"]["role"], "evaluator");
        assert_eq!(
            j["baseSkill"]["handed"], true,
            "(#479) the wire says whether the discipline was handed"
        );
        let j = CoreEvent::UnitDispatched {
            session: "run-1".into(),
            ord: 4,
            attempt: 0,
            base_skill: None,
        }
        .to_json();
        assert!(
            j.as_object().unwrap().contains_key("baseSkill") && j["baseSkill"].is_null(),
            "{j}"
        );
    }

    /// core#431 (F-3R2-010): the mutation event says whether the creator's tree was put back, and
    /// `worktreeRestored` carries what was discarded. Mutation: drop `restored`/`restoreError`
    /// from the arm and the first block fails; drop `discarded`/`head` and the second does.
    #[test]
    fn mutation_and_restore_events_carry_the_restore_outcome() {
        let changed = vec![crate::worktree_guard::ChangedPath {
            status: "M".into(),
            path: "src/App.tsx".into(),
        }];
        let j = CoreEvent::EvaluatorMutatedWorktree {
            session: "run-1".into(),
            ord: 4,
            attempt: 0,
            cli: "pi".into(),
            phase: "verify".into(),
            before_tree: "598bbb99".into(),
            after_tree: "4bffa800".into(),
            head_moved: false,
            changed: changed.clone(),
            restored: true,
            restore_error: None,
        }
        .to_json();
        assert_eq!(j["type"], "evaluatorMutatedWorktree");
        assert_eq!(j["restored"], true);
        assert!(j.as_object().unwrap().contains_key("restoreError") && j["restoreError"].is_null());
        let j = CoreEvent::WorktreeRestored {
            session: "run-1".into(),
            ord: 4,
            attempt: 0,
            cli: "pi".into(),
            phase: "verify".into(),
            tree: "598bbb99".into(),
            head: None,
            discarded: changed,
            suggestion_ref: Some("refs/wicked/suggestions/run-1/4/0".into()),
        }
        .to_json();
        assert_eq!(j["type"], "worktreeRestored");
        assert_eq!(j["suggestionRef"], "refs/wicked/suggestions/run-1/4/0");
        assert_eq!(j["tree"], "598bbb99");
        assert!(j["head"].is_null());
        assert_eq!(j["discarded"][0]["status"], "M");
        assert_eq!(j["discarded"][0]["path"], "src/App.tsx");
    }

    /// core#464: a denial gate names its CLASS on `condition` and carries the guard's restore
    /// outcome beside it, camelCase, `null`/empty where the class has none. Mutation: drop any of
    /// the additive fields from the arm and the key assertions fail; spell `restored` for a
    /// boundary deny and the second block fails.
    #[test]
    fn a_denial_gate_escalation_names_its_class_and_restore_outcome() {
        let j = CoreEvent::GateEscalated {
            session: "run-1".into(),
            ord: 2,
            condition: "evaluator_mutated_worktree".into(),
            verdict_summary: "the reproduce phase changed the tree".into(),
            verdict_summary_trimmed: false,
            attempt: 0,
            denial_source: "worktree_guard".into(),
            def_gate: false,
            output_captured: true,
            restored: true,
            discarded: vec![crate::worktree_guard::ChangedPath {
                status: "A".into(),
                path: "evidence/repro.md".into(),
            }],
            suggestion_ref: Some("refs/wicked/suggestions/run-1/2/0".into()),
        }
        .to_json();
        assert_eq!(j["type"], "gateEscalated");
        assert_eq!(j["condition"], "evaluator_mutated_worktree");
        assert_eq!(j["denialSource"], "worktree_guard");
        assert_eq!(j["defGate"], false);
        assert_eq!(j["outputCaptured"], true);
        assert_eq!(j["restored"], true);
        assert_eq!(j["attempt"], 0);
        assert_eq!(j["discarded"][0]["status"], "A");
        assert_eq!(j["discarded"][0]["path"], "evidence/repro.md");
        assert_eq!(j["suggestionRef"], "refs/wicked/suggestions/run-1/2/0");
        assert_eq!(j["verdictSummaryTrimmed"], false);
        let j = CoreEvent::GateEscalated {
            session: "run-1".into(),
            ord: 2,
            condition: "boundary_deny".into(),
            verdict_summary: "input governance denied a tool-call in unit-2".into(),
            verdict_summary_trimmed: false,
            attempt: 1,
            denial_source: "input_governance".into(),
            def_gate: false,
            output_captured: true,
            restored: false,
            discarded: Vec::new(),
            suggestion_ref: None,
        }
        .to_json();
        assert_eq!(j["condition"], "boundary_deny");
        assert_eq!(j["restored"], false);
        assert!(j["discarded"].as_array().is_some_and(|d| d.is_empty()));
        assert!(
            j.as_object().unwrap().contains_key("suggestionRef") && j["suggestionRef"].is_null()
        );
    }

    /// core#431 (F-3R2-013 / F-3R2-009): the deliver-lift, run-base and evaluator-tool-denied
    /// frames carry their outcome fields camelCase, nullable where the engine may not know.
    #[test]
    fn lift_base_and_tool_denied_events_to_json() {
        let j = CoreEvent::DeliverLiftEvaluated {
            session: "run-1".into(),
            ord: 5,
            attempt: 0,
            outcome: "conflict".into(),
            base_ref: Some("origin/main".into()),
            base_before: Some("1432c96".into()),
            base_after: Some("f57069d".into()),
            tree_before: Some("598bbb99".into()),
            tree_after: None,
            conflicts: vec!["testid-inventory.json".into()],
            note: None,
            assurance: Default::default(),
        }
        .to_json();
        assert_eq!(j["type"], "deliverLiftEvaluated");
        assert_eq!(j["outcome"], "conflict");
        assert_eq!(j["baseRef"], "origin/main");
        assert_eq!(j["conflicts"][0], "testid-inventory.json");
        assert!(j["treeAfter"].is_null() && j["note"].is_null());
        let j = CoreEvent::RunBaseResolved {
            session: "run-1".into(),
            base_ref: Some("origin/main".into()),
            base_commit: "f57069d".into(),
            local_head: "1432c96".into(),
            behind: 5,
            fetched: true,
            lifted: true,
            note: None,
            run_branch: String::new(),
        }
        .to_json();
        assert_eq!(j["type"], "runBaseResolved");
        assert_eq!(j["behind"], 5);
        assert_eq!(j["lifted"], true);
        assert_eq!(j["baseCommit"], "f57069d");
        let j = CoreEvent::EvaluatorToolCallDenied {
            session: "run-1".into(),
            ord: 4,
            attempt: 0,
            cli: "pi".into(),
            carrier: "acp".into(),
            tool: "edit".into(),
            kind: Some("edit".into()),
            path: Some("src/App.tsx".into()),
            role: "evaluator".into(),
            posture: "read-only".into(),
            reason: "r".into(),
        }
        .to_json();
        assert_eq!(j["type"], "evaluatorToolCallDenied");
        assert_eq!(j["carrier"], "acp");
        assert_eq!(j["tool"], "edit");
        assert_eq!(j["kind"], "edit");
        assert_eq!(j["path"], "src/App.tsx");
        // F-4R2-004: the payload names WHO was refused and by WHICH posture — the type name is
        // historical and a creator fenced to its deliverable roots rides the same event.
        assert_eq!(j["role"], "evaluator");
        assert_eq!(j["posture"], "read-only");
    }

    /// FINDING-012: the `cliUsage` wire frame must expose the cache breakdown, so the studio Burn
    /// panel can attribute per-unit cost to cache reuse vs fresh work. `inputTokens` stays the TOTAL
    /// (fresh + cache), and `cacheReadTokens`/`cacheCreationTokens` are the breakdown of it.
    /// Mutation: drop either key from the to_json arm and the corresponding assertion fails.
    #[test]
    fn cli_usage_to_json_exposes_the_cache_breakdown() {
        let ev = CoreEvent::CliUsage {
            session: "run-1".into(),
            ord: 0,
            attempt: 0,
            input_tokens: 85_990,
            output_tokens: 83,
            cache_read_tokens: 34_098,
            cache_creation_tokens: 26_103,
            cost_usd: Some(0.409099),
        };
        let j = ev.to_json();
        assert_eq!(j["type"], "cliUsage");
        // The total is fresh + cache, unchanged from before (FINDING-058), so cost stays explicable.
        assert_eq!(j["inputTokens"], 85_990);
        // The new breakdown — the whole point of the finding.
        assert_eq!(j["cacheReadTokens"], 34_098);
        assert_eq!(j["cacheCreationTokens"], 26_103);
        // A breakdown OF the total, never additional: the two cache parts cannot exceed input.
        assert!(
            j["cacheReadTokens"].as_u64().unwrap() + j["cacheCreationTokens"].as_u64().unwrap()
                <= j["inputTokens"].as_u64().unwrap(),
            "cache split must be a subset of the input total"
        );
    }

    /// DES-TEAMING-002 §4.6 / §10: team communication is `wicked.team.*` on the bus, never a
    /// CoreEvent. The DES-001 team variants are deleted, not mirrored; this pins that no CoreEvent
    /// tag carries their names.
    #[test]
    fn no_core_event_carries_a_deleted_team_tag() {
        let src = include_str!("event.rs");
        // Assembled at runtime, so this test's own text never matches.
        for tag in [
            ["advice", "Delivered"],
            ["worker", "AdviceResponse"],
            ["unit", "Checkpoint"],
            ["monitor", "Attached"],
            ["monitor", "Finding"],
        ] {
            let quoted = format!("\"{}\"", tag.concat());
            assert_eq!(
                src.matches(&quoted).count(),
                0,
                "{quoted} still in event.rs"
            );
        }
    }
}
