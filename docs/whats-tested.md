# Core tests and limits

**Tested** means a named automated test covers the behavior. **Not tried yet** means the full setup still needs a run. **Beta** marks known rough edges. **Checked on this release** requires a passing check on the exact build you install.

These links point to automated checks in this checkout. No entry claims a release pass. The Rust workspace and the native Node add-on have [separate test commands](../.github/workflows/ci.yml#L175).

## Planning and integration

| What the check covers | Status | Automated test |
|---|---|---|
| Infer earlier build steps as inputs to a test that omits its dependencies. | Tested | [`compose_gives_a_step_without_depends_on_its_implicit_inputs`](../src/plan.rs#L3525) |
| Reject the reversed order in the [Rust example](../README.md#check-a-plan-in-your-own-rust-project) with `evaluator_precedes_creator`. | Tested | [`compose_refuses_an_evaluator_before_its_creator`](../src/plan.rs#L3582) |
| Reject replacing or removing a catalog step’s pinned validator. | Tested | [`a_step_cannot_swap_its_entrys_pin_for_another_approved_pin`](../tests/catalog_compose.rs#L287) |
| Limit a project’s override of a built-in preset to that project. | Tested | [`c_a_project_preset_shadows_a_builtin_only_there`](../tests/presets.rs#L431) |
| Return the ordered catalog, roles and evidence flags from the binding’s Rust serializer. | Tested | [`catalog_json_is_the_catalog_in_order`](../crates/wicked-core-ts/src/lib.rs#L4205) |
| Include titles and descriptions for built-in presets in the binding’s JSON. | Tested | [`list_presets_json_carries_the_builtin_descriptors`](../crates/wicked-core-ts/src/lib.rs#L4386) |
| Pause a Node run before the first unit, approve it and read completed output with a stub worker. | Tested | [`smoke.mjs`, `main()`](../crates/wicked-core-ts/smoke.mjs#L70) |

## Approval and recovery

| What the check covers | Status | Automated test |
|---|---|---|
| Pause before building when the plan lacks a declared scope. | Tested | [`t2_g_c_a_build_plan_with_no_declared_scope_pauses_before_build`](../tests/plan_approval_gate.rs#L443) |
| On approval, start the waiting unit once and keep the attempt number. | Tested | [`d_approve_dispatches_the_cursor_unit_once_and_keeps_the_attempt`](../tests/plan_approval_gate.rs#L696) |
| Reopen a local store, find the same pending decision and approve it. | Tested | [`g_a_restart_while_paused_keeps_the_gate_open_and_resumable`](../tests/plan_approval_gate.rs#L981) |
| Cancel the run when a person rejects its confirmation gate. | Tested | [`gate_reject_cancels_the_run`](../tests/p2_gates.rs#L229) |
| Offer another eligible worker after a launch failure specific to one seat. | Tested | [`a_seat_specific_launch_failure_offers_reassignment_to_the_other_seats`](../tests/launch_refusal_gate.rs#L287) |
| Pause without dispatching when all eligible seats are out of service. | Tested | [`an_all_benched_distribution_parks_at_the_dead_seat_gate_and_reject_cancels`](../tests/dead_seat_gate.rs#L188) |
| In a run configured for stand-ins, wait for consent and reject a stale decision. | Tested | [`without_consent_the_run_parks_at_stand_in_needed_and_a_grant_continues`](../tests/stand_in_review.rs#L343) |
| Check reviewer identity against both worker credentials and observed providers. | Tested | [`identity_uses_the_attempt_before_last_seen_and_always_the_seat_key`](../src/observed_provider.rs#L312) |
| Identify the stand-in reviewer on the run record. | Tested | [`a_one_seat_aware_run_with_consent_reviews_on_a_stand_in`](../tests/stand_in_review.rs#L241) |

## Reviews and delivery

| What the check covers | Status | Automated test |
|---|---|---|
| Keep a failed verdict when a worker turn also fails. | Tested | [`a_planted_fail_in_a_failed_turn_is_the_verdict_and_never_fails_over`](../tests/verdict_is_not_a_worker_error.rs#L183) |
| Preserve an explicit decision to require or skip quality checks on reassessment. | Tested | [`an_operator_decision_is_never_rescored_or_revoked`](../src/qe_acceptance/tests.rs#L96) |
| Revoke an automatic waiver when dispatching a later unit that can change the working tree. | Tested | [`any_tree_changing_unit_after_a_waiver_revokes_it`](../src/qe_acceptance/tests.rs#L563) |
| After three failed handoff rounds in power mode, wait for a person to decide. | Tested | [`a_hand_off_that_keeps_failing_goes_back_three_rounds_then_waits_for_the_operator`](../src/actor/power_tests.rs#L593) |
| Pause on a delivery refusal and retry that phase after approval. | Tested | [`a_deliver_refusal_parks_at_an_escalation_gate_and_approve_re_runs_the_phase`](../tests/deliver_refusal_gate.rs#L240) |

## Storage

| What the check covers | Status | Automated test |
|---|---|---|
| Read an ordered run history from a file-backed engine with no live subscriber. | Tested | [`a_run_with_no_subscriber_still_has_a_readable_event_history_afterwards`](../tests/event_log_e2e.rs#L272) |
| Respect the caller’s shutdown deadline and confirm success once the actor stops. | Tested | [`shutdown_keeps_each_callers_bound_and_answers_true_once_stopped_2101`](../src/actor.rs#L47220) |
| Return false when the engine cannot write the event log at shutdown. | Tested | [`shutdown_answers_false_when_the_log_cannot_be_written_2101`](../src/actor.rs#L47284) |
| Omit the persistent event log for an in-memory store. | Tested | [`an_in_memory_store_has_no_log_root`](../src/event_log.rs#L1531) |
| Create local memory and knowledge files only for stores kept local. | Tested | [`postgres_directed_sidecars_are_not_created_and_local_ones_are`](../src/actor.rs#L774) |
| Report team memory and knowledge as unavailable through direct engine operations. | Tested | [`team_store_commands_answer_unavailable_not_empty`](../src/actor.rs#L814) |
| Reject a PostgreSQL specification in a Rust build without the feature. | Tested | [`postgres_spec_fails_closed_without_feature`](../crates/wicked-apps-core/src/store_any.rs#L551) |
| Select the PostgreSQL opener in the binding’s Rust build. This test expects a connection error on a closed port. | Tested | [`the_addon_opens_a_postgres_spec_with_the_postgres_backend`](../crates/wicked-core-ts/src/lib.rs#L3997) |
| Derive different graph schemas for different remote keys. | Tested | [`team_mode_gives_each_remote_its_own_schema_and_never_shows_the_password`](../tests/team_graph.rs#L72) |

The optional [`postgres_open_store_any_round_trip`](../crates/wicked-apps-core/src/store_any.rs#L505) needs the Rust feature and a configured test database. It returns early without `TEST_POSTGRES_URL`. A store round trip covers less than resuming a workflow in your service.

## Repository tools and execution settings

| What the check covers | Status | Automated test |
|---|---|---|
| Keep the full test selection without a usable graph or workspace. | Tested | [`without_a_usable_graph_or_workspace_the_full_suite_runs`](../src/floor_affected/tests.rs#L316) |
| Filter steering rules by type and include retired rules on request. | Tested | [`steering_type_facet_and_listing_work_end_to_end`](../tests/rules_steering_cli.rs#L71) |
| Recompute requirements coverage from a fixture store. | Tested | [`coverage_emitter_writes_a_store_recomputed_report`](../tests/coverage_cli.rs#L56) |
| Default the worker environment to containers when the CLI helper receives no choice. | Tested | [`products_default_the_seat_floor_to_container_and_keep_an_explicit_choice`](../src/container_floor.rs#L8651) |
| Recognize the three check runners and reject an unknown setting. | Tested | [`the_runner_switch_reads_auto_container_and_sandbox_and_refuses_a_typo`](../src/checks_container_tests.rs#L394) |
| Require a configured Kubernetes context or managed configuration. | Tested | [`k8s_no_configured_cluster_is_no_cluster_never_the_current_context`](../src/k8s/tests.rs#L166) |
| Parse the README’s local model example with its default disabled and enabled. | Tested | [`the_documented_example_parses_with_its_options_enabled`](../src/local_models.rs#L962) |
| Match a configured worker to the chat protocol it requires. | Tested | [`a_cli_is_served_only_when_admitted_and_its_wire_is_there`](../src/local_models.rs#L1169) |

## Rule imports and decisions

[Try a local rule set](../crates/wicked-governance/README.md) or [inspect an evaluation](../crates/wicked-governance/TESTING.md#run-it--cli). Tests that emit pending service requests stop before the administrator acts.

| Behavior | Status | Automated check |
|---|---|---|
| Import three advisory rules and recall them only under the matching testing type. | Tested | [`the_testing_starter_ingests_advisory_and_recalls_by_type`](../tests/testing_starter_seed.rs#L46) |
| Match the shipped corpus to the expected IDs and group every rule. | Tested | [`the_seed_corpus_mints_exactly_the_expected_rules_and_rulesets`](../crates/wicked-governance/tests/seed_corpus.rs#L33) |
| Parse the evaluation guide’s Markdown example and distinguish a blocked action from an allowed one. | Tested | [`testing_md_example_ingests_verbatim_and_its_trigger_fires_on_the_documented_sample`](../crates/wicked-governance/tests/testing_md_example.rs#L60) |
| Replay a file against an effect-bearing rule and inspect fired IDs and rule coverage. | Tested | [`rules_eval_replays_a_corpus_file_against_an_effect_bearing_doc`](../tests/cli_smoke.rs#L161) |
| Recall the built-in stack rule after a fresh actor starts. | Tested | [`a_fresh_store_recalls_pol_2101_after_boot`](../tests/steering_packs_boot.rs#L17) |
| Seed the same packs twice without restoring a retired rule. | Tested | [`the_seed_is_insert_only_and_never_resurrects_a_retired_rule`](../src/steering_packs.rs#L657) |
| Import and recall the editor’s grant rules. | Tested | [`the_editor_defaults_pack_ingests_and_recalls_its_rules`](../tests/editor_defaults_pack.rs#L21) |
| Write a manifest for an import into local enforcement, discovery and knowledge stores. | Tested | [`fanout_lands_in_all_lanes_and_writes_the_manifest_receipt`](../tests/rules_fanout_cli.rs#L58) |
| Mark a Crew API import as pending and emit its payload. | Tested | [`crew_api_enforcement_emits_the_post_payload_and_pending_manifest`](../tests/rules_fanout_cli.rs#L181) |
| Retire an imported rule in the local stores and verify it disappears from active recall. | Tested | [`retire_by_id_propagates_all_lanes_in_one_op_and_recall_stops_serving_it`](../crates/wicked-governance/src/retire.rs#L843) |
| Leave a Crew retirement pending even when the local changes are verified. | Tested | [`a_crew_api_enforcement_lane_is_recorded_pending_never_written`](../crates/wicked-governance/src/retire.rs#L996) |

## What still needs a run

| Setup | Status | What to verify |
|---|---|---|
| [Your shared rule service](../crates/wicked-governance/docs/break-glass-kill-switch.md) | Not tried yet | Confirm the configured destinations, an authorized API change and the actual service and worker readbacks on a disposable deployment. |
| [Your own host application](embedding-core.md#connect-your-own-workers) | Not tried yet | Build the examples with your pinned dependencies. Repeat the stub flow with your worker, permissions and approval UI. |
| [Your PostgreSQL deployment](embedding-core.md#storage-and-shutdown) | Not tried yet | Confirm which process owns each store. Restart your service with a decision pending and check the run and its event history. |
| [Your cluster and local model](embedding-core.md#configure-workers-and-checks) | Not tried yet | Check the actual worker image, cluster limits, model connection and repository checks on the target platform. |

[Back to the README](../README.md)
