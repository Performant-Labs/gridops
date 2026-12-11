# Handoff-S: Phase 8 - Break the uncertain-placement authority deadlock (#316)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock
**Issue:** #316
**Spec:** `docs/handoffs/0316-authority-deadlock/brief.md` (the issue body, rewritten after plan review; design 1 to 7, AC1 to AC10)
**Handoff-T reviewed:** `docs/handoffs/0316-authority-deadlock/handoff-T-green.md` (and `handoff-T-red.md`)
**Handoff-A reviewed:** `docs/handoffs/0316-authority-deadlock/handoff-A.md` (round 2, PASS) and `handoff-A-dup.md` (PASS)
**Handoff-F reviewed:** `docs/handoffs/0316-authority-deadlock/handoff-F.md`
**Operator-facing report:** none. This is a non-visual audit (see below).

## A precondition

Confirmed. `handoff-A.md` round 2 returns PASS (round 1's two BLOCKs are resolved by 1b and 2B). `handoff-A-dup.md` returns PASS.

## T precondition

Confirmed. `handoff-T-green.md`: "Blocking issues: None". Its one failing run is the timing test `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`. T-red recorded it failing on the pre-change code, and it passes alone, so it is a load flake and not this change's. `git diff ee240ca..HEAD` shows only handoff files changed since T-green, so its Tier 1 and Tier 2 results stand for the code I audited.

## Visual-diff-tool precondition

Not applicable, and I did not run a visual diff. The brief and A's handoff both say there is no new screen. The only UI change is one string in `waitingReason` (`src/features/fleet/fleet-profile-section.tsx:98`, a `Record<string, string>` lookup keyed by the admission reason code). `npm run lint` and `npm test` (764) pass. The reason codes are plain strings with no closed enum in Rust, SQL or TypeScript (I grepped `target_not_granted` and `machines_offline`), so the new `uncertain_placements` code cannot fail a parse. I treated this as a non-visual audit: no rendered layout changed, so there is nothing for a pixel diff to compare. O or the operator can overrule that reading. My tool set has no Chrome MCP tools, so a visual audit would not have been possible in this session anyway.

## Preview / spec sanity check

No defect in the spec. Design 1's third bullet explicitly allows the outcome "a cleanup can't address it; it stays uncertain and visible, and the PR says why", and F took that branch (see Spec compliance). Nothing in the brief contradicts a convention of the domain, so no ADVISORY-HOLD.

## Spec compliance

I read the production diff `bc88757..HEAD` in full (core, reconciler, API, UI, docs, migration) and checked the claims below against the code, not against F's handoff.

| Requirement | Compliant | What I checked |
|---|---|---|
| **Design 1 (1b): settle only on the agent's `Cleaned` proof** | YES | `reconciled()` (`registry/inventory.rs`) lost only its uncertain clause. No new release path: settlement is still `apply_to_placement` then `release` (`registry/commands.rs`, `Cleaned` arm, quoted in `evidence.md`). Nothing infers absence from inventory, elapsed time or "no command outstanding". Tests `a_failed_cleanup_settles_nothing`, `an_unanswered_...`, `an_undelivered_...` pin it. |
| **Design 1, third bullet: uncertain placement with no `RunnerStarted`** | YES (stays uncertain, visible, reasoned) | I verified F's claim in `crates/gridops-host-agent/src/dispatch.rs:259-273`: the agent runs a `Cleanup` only when `environment.local_identity == expected_resource`. That identity is bound only at `RunnerStarted` (`bind_local_identity`, `dispatch.rs`), and the server learns it only from that evidence (`fleet.rs` `finish`, `succeeded_evidence`). So no server-issued cleanup can address such a placement. It stays `uncertain`, listed in `uncertain:<host>`, until the admin repair. The wording for the PR is in handoff-F. |
| **Design 2 (2B): one grant, new work gated separately** | YES | `reconciled()` no longer withholds authority, so `work_authority` grants it. `fleet_host_takes_new_work!` (`fleet/targets.rs`) is defined once as `#[macro_export]`, counts uncertain placements of any epoch, and is applied in `candidates`, `diagnose` (new `settled` step), `fleet_authorized_backends!` (so `machine_ready`, `machine_available`, `Room::load`), `host_has_authority`, and inside `issue_command`'s IMMEDIATE transaction for `StartRunner` and `PrepareEnvironment` (ruling 14). No protocol, poll or agent change: `git diff` touches no `gridops-host-agent` file and no `protocol/` file. |
| **Design 2: sweep every reader of `authority_expires_at`** | YES | I re-ran the grep over non-test sources. Every file it lists (admission, placement, targets, registry/commands, handshake, inventory, output, mod, retire, delete, protocol, agent supervisor) appears in handoff-F's sweep with a verdict. The remaining hits (`cursor.rs:468`, `protocol/renewal.rs:100`) are test fixtures and a wire field. Every `issue_command` caller is listed too: `reconciler/src/fleet.rs:585, 665, 678, 731`. |
| **Design 2: new work comes back at once** | YES | The predicate is live SQL, so the moment the last uncertain row settles, admission and queue assignment see the host as eligible. Asserted after settling in e2e #1, core #7, reconciler #10 and queue tests #11 to #13. |
| **Design 3: visible, not silent** | YES | `issue_command` returns `IssuedCommand { Issued, Duplicate, Refused(IssueRefusal) }` (`#[must_use]`). All four callers updated. Only refusals add 1 to `fleet_hosts.refused_command_count` (migration 0055, additive `NOT NULL DEFAULT 0`) in the refusing IMMEDIATE transaction, then `tracing::warn!`. A duplicate does neither. No metrics crate. The `uncertain:<host>` concern is extended in place (`health_live.rs`), from `unconfirmed::host_unconfirmed`, which the admin-gated `unconfirmed_placements` also calls, so the SELECT exists once and no principal is invented (ruling 11). |
| **Design 4: queue assignment skips pools with no eligible host** | YES | One eligibility fragment (`fleet_platform_eligible!`) is owned by `fleet::targets`, built from `fleet_authorized_backends!` plus the shared `fleet_profile_selects_host!`. `profile_selector_predicate()` now returns that macro, so the selector rule is not copied. `autoscaling.rs` splices exported macros and calls no `fleet` function. `eligible` is added once to `QueuedJobCandidate`, which both candidate functions select. `assign_queued_jobs` treats an ineligible pair as having no room, so `queued_job_owners` and `waiting_owners` change together. `pool_choice_tier!` is untouched and there is no GitLab-only assignment function. The built-in-host branch of `pool_platforms!` is `1 AS eligible`. Eligibility is per (job, pool) over the platforms that run the job (ruling 12): the GitHub label rule is extracted to `github_platform_runs_job!` and shared by the JOIN and the `eligible` column. |
| **Design 4: webhook `scale_for_queued_job`** | YES | No ownership rule added. F records the verdict (it sizes by `assigned_queued_jobs`, the extended rule: `webhooks.rs:909`). |
| **Design 5: settlement reuses the registry helpers** | YES | No third copy of the release SQL: `git diff` adds no `release` or `erase_bootstrap` SQL. |
| **Design 6: stale epoch** | YES | F confirmed with test #6 that such a placement was stranded twice over (`issue_command` required `p.host_epoch=h.epoch`, and `UNDELIVERABLE` cancelled any command whose row epoch isn't current). The fix keeps the row at the placement's epoch (composite FK), seals the envelope to the host's current epoch (the agent's `validate_binding`), lets `UNDELIVERABLE` pass a pending command whose sealed epoch is current, and allows only a `Cleanup` across epochs. Release is still only on `Cleaned`. For commands with no sealed epoch in the payload, `json_extract(...) IS NOT h.epoch` is true, so the old test applies unchanged. `UNRECEIVED` keeps the row epoch on purpose. I read the delivered branch of `UNDELIVERABLE` (deadline only) and `finish`'s re-issue: a stale-epoch cleanup whose answer is lost is swept at its deadline and re-issued under a new key, so it is not stranded. |
| **Design 7: `5dfb0b3f` clears after a server deploy** | YES (by construction) | The lossy host's agent heartbeats, the session goes `reconciling` to `ready` with authority, `finish` re-issues the cleanup (the placement has `RunnerStarted` evidence, since a cleanup was issued for it), `poll_commands` delivers it, the docker helper answers `cleaned` for the missing container (`docker.rs:1304-1310`), and `release` settles it. Test #1 reproduces this path end to end with a real agent. No agent upgrade, no protocol change. |
| **AC1 Deadlock broken** | YES | e2e `uncertain::an_uncertain_placement_is_settled_by_the_agents_cleanup_and_the_machine_works_again`: delivery asserted through `poll_commands` (`attempt_count>=1`, FakeDocker ran it once), `local_absence_proven_at` set, allocation `released`, host ready, new runner admitted. |
| **AC2 No release without proof** | YES | Three e2e tests: failed, unanswered (late `Cleaned` then settles), undelivered after a day. Each asserts unsettled state, and the health concern names the placement. |
| **AC3 New-work gate, one test per path** | YES, with one note | Admission and the scaler's checks: core #7. Start issue inside `issue_command`: core #8. Start issue through `register_and_start`, no registration minted: reconciler #10. Retry: e2e #5. Autoscaling: `fleet_queue_eligibility` #11 to #13. The note: `Room::load` has no test of its own (see advisory 1). |
| **AC4 Eligibility returns** | YES | Asserted after settling in #1, #7, #10 and #11 to #13. |
| **AC5 Queue fall-through** | YES | #11 (GitHub, older pool pinned by a profile host selector to the held host; both `queued_job_ownership` and `waiting_job_ownership`; after settling, jobs return to `linux-host-i`), #12 (GitLab, Choose-first pool; `waiting_gitlab_jobs` owner and `assigned_queued_jobs`), #13 (mixed platforms). |
| **AC6 Visible** | YES | Reconciler #9 asserts one warning naming placement and `cleanup`, and the count 1 then 2 over two passes; with authority back, the same minute's re-issue is a duplicate with no warning and no count. Health detail pinned by e2e #2 and #4. |
| **AC7 Stale epoch** | YES | e2e #6, plus the fix above. No stop-and-report was needed. |
| **AC8 Sweep** | YES | Both tables are in handoff-F with verdicts (caller table and reader table). Stranding ones have tests (#1, #6, #8, #10). |
| **AC9 Docs** | YES | `docs/fleet-agent.md` "Uncertain placements" covers: what uncertain means, settled only on the host's cleanup proof, new work withheld, pool fall-through, recovered machines, and the not-cleanable case with the admin repair. `docs/fleet-automation.md` has the `uncertain_placements` row. I grepped docs, `src` and `crates` for stale claims that an uncertain placement withdraws authority and found none (the module comment in `unconfirmed.rs` and the `inventory.rs` comment were updated). The existing UI badge text "Unconfirmed jobs keep this machine from taking new ones" is already accurate under 2B. |
| **AC10 Checks** | YES | `cargo fmt --check`, clippy `-D warnings -A clippy::unused_async_trait_impl`, `cargo test --workspace --locked --no-fail-fast` (1532 passed, 1 load flake), `npm run lint` and `npm test` (764) all pass per T-green. I did not re-run them (that is T's tier). |
| **Out of scope respected** | YES | No inventory-based resolution, no protocol, poll, agent or envelope change, no force-clean API, no epoch-bump change, no `NEXT_DELIVERY` change. |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | `HostLiveRead.uncertain_placements` is an additive field. No HTTP contract or protocol type changed. The `uncertain:<host>` concern keeps its key; only the detail text grows. |
| Error handling | PASS | Refusals are typed (`IssueRefusal`), counted and logged, not swallowed. The four callers handle the enum explicitly (`.issued().is_some()`, or `let _ =` with a comment saying where the refusal is recorded). `IssuedCommand` is `#[must_use]`. |
| UI/UX match to spec | PASS | One additive waiting-reason string. No new screen (A: wireframe N/A). |
| Accessibility | N/A | No markup change. |
| Architecture gate | PASS | A round 2 PASS, A-dup PASS. No conflict between my findings and A's verdicts. I agree with A-dup's three warn findings (admission's Rust `host_selector_matches` as a pre-existing third expression of the selector rule; `UNDELIVERABLE`'s sealed-epoch rule; `pool_platforms!` embedded twice). |
| Code organization | PASS | No `TODO`/`FIXME`/`dbg!`/`println!`/`unwrap`/`expect`/`panic!`/`unsafe` in the added lines (grepped). Macros are documented with their binds, as the neighbouring macros are. One stale doc comment (advisory 2). |
| Security | PASS | `UNDELIVERABLE` reads the sealed epoch from the server's own stored envelope, not from the agent. The agent still validates the binding. Across epochs only a `Cleanup` is issued, and it releases only on the agent's `Cleaned`. No secret handling touched. |
| Performance | PASS | The new correlated `NOT EXISTS` runs against `workload_placements`, which has a `host_id` index path; added queue SQL is per (job, pool, platform) over small tables. `pool_platform_labels` now also evaluates the `eligible` column it ignores (advisory 5); the profile count is small. |
| Visual regression | N/A | See the visual-diff section. No Playwright VR suite covers this surface. |
| Naming consistency | PASS | `fleet_*` macro prefix matches `fleet_machine_now!`. Reason code `uncertain_placements` matches the sibling `machines_failing_starts` style. Migration `0055_fleet_host_refused_commands.sql` is the next number on master (`0054` is the last on `origin/master`). A later PR (#318) may need to renumber on rebase, as the brief says. |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

### Test quality (§7 rubric)

13 new tests plus 4 repaired existing ones, for a change spanning admission, queue ownership, delivery, the reconciler, fleet health and a migration. That is proportionate (§5): each new branch of behaviour has one test, and the unit-of-test is a code path, not a data value (§3).

- **Names one behaviour and fails for the right reason (§7.1, §7.2).** T-red recorded each of the 13 failing at the assertion it pins, not on a compile or setup error. T-green mutated `fleet_host_takes_new_work!` to never exclude and re-ran: 8 gating tests fail (#1, #5, #6, #7, #8, #10, #11 to #13), and the four that pin other behaviour (#2, #3, #4, #9) correctly survive.
- **Tier-correct, non-duplicative (§7.3).** Delivery through the poll and the agent's envelope check can only be shown with a real agent (e2e). Admission SQL and the issue-time race guard are core service tests. Queue ownership is a core integration test. The refusal log and count need the reconciler's log capture. The three AC2 e2e tests (`fleet_http/uncertain.rs`: failed, unanswered, undelivered) share assertion helpers (`assert_unsettled`, `assert_named_in_fleet_health`) but exercise three different failure paths (runtime failure, lost answer, never delivered), so they are not a fan-out of one branch. Core #8 and reconciler #10 both cover the start gate, at different layers: #8 pins the race guard inside `issue_command` that #10 cannot reach, and #10 pins that no upstream registration is minted. I found no test to delete or merge.
- **Behavioural (§7.4).** They assert row states, delivered attempts, ownership results and log lines, not internals. `issue_command`'s return type is deliberately not pinned (T-red choice 5), so F's enum change needed no test edit.
- **Smells (§6).** None found: no assertion-free or tautological test, no unreachable outcome, no snapshot, no mock-shaped test.
- **Repaired tests (`fleet_schema.rs`, `gitlab_pool_fleet.rs`).** The schema repair adds the 0055 column to the three added-column lists and to `ADDED_BY_0050`, so the byte-for-byte comparison still strips only the known column. The `gitlab_pool_fleet.rs` repair unlinks `gl-pool` so these tests keep their #181 intent (a pool counts its own GitHub and GitLab jobs), with a comment pointing at `fleet_queue_eligibility.rs` for the fall-through. It leans on the "over-capacity keeps the first pool" rule, which T-green recorded. This is a legitimate repair, not a weakened assertion.

## Scope check

F delivered the brief's scope. Production changes sit on the surfaces the design names (core, reconciler, API health detail, one UI string, docs, one migration). Items beyond a literal reading of the brief are each tied to a ruling or to design 6: the `UNDELIVERABLE` sealed-epoch rule (design 6), `github_platform_runs_job!` (an extraction so compatibility and eligibility share one label rule), and the `uncertain_placements` UI string (without it the new admission reason would show no text). F noted the change spans more than six files and why it was not split (T's RED suite covers all of them). No under-delivery found.

## Verdict

PASS — all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

## Advisory notes

None of these block. Each is a candidate for the PR body or a follow-up.

1. **`Room::load` has no test of its own (AC3, "the scaler's room").** It takes the rule through `authorized_backends!()`, which is `fleet_authorized_backends!("?")`, so it cannot diverge from `machine_ready` and `machine_available` (core #7) without un-sharing the macro. A separate test would re-prove that branch (§4), so I did not ask for one. F's sweep line cites tests #1, #6 and #7 for `Room::load`, but they reach it only through the shared macro and `machine_ready`. The PR sweep should say that rather than imply direct coverage. If O wants the literal "one test per path", the smallest test is a `choose_platform` call (`targets.rs:1738`) on the #7 fixture, asserting no room while the placement is uncertain.
2. **A doc comment is now wrong.** `crates/gridops-core/src/autoscaling.rs:398-403` still says owners "depend only on the queued jobs, the pools and their busy counts" and that "ownership can't alternate between ticks on its own". Eligibility now also depends on host heartbeat age, authority expiry and uncertain placements, so a host flapping offline for more than 45 s can move a queued job to the next pool and back. That is the behaviour design 4 asks for, but the comment should say so.
3. **The `uncertain:<host>` detail promises a cleanup that some placements never get.** `health_live.rs:319` says the machine "takes no new work until the agent's cleanup proves it gone". For a placement with no confirmed start (design 1, third bullet) no cleanup is ever issued; it waits for the administrator's repair. The concern links to the machine page, and the docs say this, but the detail text could add "or an administrator repairs it".
4. **Log and count volume.** A refused per-pass `inspect` or `cleanup` warns and writes `refused_command_count` once per pass: for a host with no authority, and for a `running` placement left on an earlier epoch (its inspect is now refused with `StaleEpoch`, where it used to be silent). A and ruling 16 accepted the cost. If the log volume matters in production, a later change could log a refusal only when its reason changes.
5. **`pool_platform_labels` evaluates an unused column.** `pool_platforms!` now carries the `eligible` EXISTS, which `pool_platform_labels` ignores. The cost is small (a handful of platform rows) but it is work with no reader.
6. **The `UNRECEIVED` choice has no direct test.** T-green noted it too. I traced it: a stale-epoch cleanup whose answer is lost is not matched by `UNRECEIVED` (row epoch), is swept at its deadline, and `finish` re-issues it under a new key, so it is not stranded.
7. **Residual case for O.** An uncertain placement whose start was never confirmed (no `RunnerStarted` evidence) is still not auto-settled and still blocks new work on its host until an administrator repairs it. That is no worse than before (the host took no work then either), and the queue no longer stalls behind it because the pool passes its jobs on. The brief allows this outcome; the PR must say so.

## Notes for O: what the PR body must carry

The brief requires these in the PR, and they are in handoff-F, not in any file the PR will include by itself:

- Title `fix(fleet): break the uncertain-placement authority deadlock, and pass queued jobs on from pools with no eligible host`, body `Closes #316`.
- Both sweep tables from handoff-F (every `issue_command` caller, every reader of `authority_expires_at`, each with its verdict). Reword the `Room::load` line per advisory 1.
- The webhook verdict (`scale_for_queued_job`: no ownership rule of its own; it sizes by `assigned_queued_jobs`).
- The design 1, third bullet wording from handoff-F: "An uncertain placement whose start the agent never confirmed is not cleaned automatically: the agent cleans only the runtime object its journal recorded for the placement, which the server never learned. It stays uncertain, named in fleet health, until an administrator repairs it."
- Design 6: the stale-epoch placement was stranded twice over and is fixed; the `UNDELIVERABLE` rule change is a server-side delivery rule and not a protocol, poll-filter or agent change.
- The known `classifier_cache_contract_tests` timing flake (pre-existing, passes alone), so a CI red on it is not read as this change's.
- #318 runs in parallel: whichever merges second rebases and may renumber migration 0055.
