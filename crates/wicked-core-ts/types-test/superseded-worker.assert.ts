// Compile-time assertions over the core#2053 frames in `index.d.ts` (`scripts/finalize-dts.mjs` is
// their source of record): `unitReassigned.supersededAttempt` and `supersededWorkerExited`.
//
// Nothing here runs: `npm run typecheck` (`tsc --noEmit -p types-test/tsconfig.json`) either
// compiles this file or fails, and every `@ts-expect-error` below fails the build if the line it
// guards STOPS being an error (i.e. the contract loosened).
import type { CoreEventJson, SupersededWorkerExitedEventJson, UnitReassignedEventJson } from '../index'

/** `true` iff `A` and `B` are the same type (mutual assignability under conditional-type identity). */
type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2
  ? true
  : false

// `supersededAttempt` is a REAL property, `number | null` (Rust `Option<u32>`): never absent, never
// `unknown` through the index signature.
const supersededIsNumberOrNull: Equal<UnitReassignedEventJson['supersededAttempt'], number | null> = true
const exitAttemptIsNumber: Equal<SupersededWorkerExitedEventJson['attempt'], number> = true
const exitOrdIsNumber: Equal<SupersededWorkerExitedEventJson['ord'], number> = true
const exitTag: Equal<SupersededWorkerExitedEventJson['type'], 'supersededWorkerExited'> = true

const reassigned: UnitReassignedEventJson = {
  type: 'unitReassigned',
  session: 'run-1',
  ord: 3,
  attempt: 1,
  previousCli: 'a',
  newCli: 'b',
  previousAttemptReaped: false,
  distinctnessFallback: null,
  supersededAttempt: 0,
}
// A re-seat at a gate supersedes no worker.
const reseated: UnitReassignedEventJson = { ...reassigned, supersededAttempt: null }
// @ts-expect-error — `supersededAttempt` is always sent (`null` when none), so a literal must carry it
const noSuperseded: UnitReassignedEventJson = {
  type: 'unitReassigned',
  session: 'run-1',
  ord: 3,
  attempt: 1,
  previousCli: 'a',
  newCli: 'b',
  previousAttemptReaped: false,
  distinctnessFallback: null,
}
const exited: SupersededWorkerExitedEventJson = { type: 'supersededWorkerExited', session: 'run-1', ord: 3, attempt: 0 }
// @ts-expect-error — the exit names the superseded attempt
const exitNoAttempt: SupersededWorkerExitedEventJson = { type: 'supersededWorkerExited', session: 'run-1', ord: 3 }

// Additive: both are `/ws` frames, so consumers reading the base shape keep working.
const asFrame: CoreEventJson = exited

// The reader pairing (crew#2024 item 4): every superseded attempt has its exit frame.
const paired = (r: UnitReassignedEventJson, e: SupersededWorkerExitedEventJson): boolean =>
  r.supersededAttempt !== null && r.ord === e.ord && r.supersededAttempt === e.attempt

void supersededIsNumberOrNull
void exitAttemptIsNumber
void exitOrdIsNumber
void exitTag
void reseated
void noSuperseded
void exitNoAttempt
void asFrame
void paired
