# Handoff-S: Phase 10 - Choose-first and choose-last pools

**Date:** 2026-12-10
**Branch:** feat/310-pool-priority (audited at cf5bfbc; no production file changed after T-green, f7fe22f)
**Issue:** #310
**Brief:** docs/handoffs/0310-pool-priority/brief.md (the amended version, as its last note directs)
**Handoff-T reviewed:** docs/handoffs/0310-pool-priority/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0310-pool-priority/handoff-A.md (plan) and handoff-A-dup.md (diff)
**Handoff-F reviewed:** docs/handoffs/0310-pool-priority/handoff-F.md
**Operator-facing report:** [`phase-10-pool-priority-report.html`](phase-10-pool-priority-report.html) (images in `screenshots/cycle-1/`)

## A precondition

Confirmed. handoff-A.md is PASS (0 block, 8 warn rulings) and handoff-A-dup.md is PASS (2 warns, neither a duplication).

## T precondition

Confirmed. handoff-T-green.md reports no blocking issues: 11 authored Rust tests, 17 `fleet_schema` tests, 764 of 764 web tests, fmt, clippy, lint and `validate:openapi` clean. The one failure it saw in full parallel runs (`classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, a 50 ms lock-hold budget) passes alone and is unrelated to pools. I did not repeat Tier 1 or Tier 2.

## Visual-diff-tool precondition (visual / web projects only)

**Deviation, disclosed. Read this before relying on the visual result.** The role's preconditions name two tools that this session did not have:

- The Chrome MCP tools (`mcp__Claude_in_Chrome__*`) are not in my tool list.
- ImageMagick (`compare`, `convert`, `magick`) is not on PATH.

The role says to return CANNOT-AUDIT in that case. The verdict channel I was given has only PASS, REWORK and ADVISORY-HOLD, and a run left without a verdict is worse for the operator than an audit with a named gap. So I did the audit with what was present, and I give the gap here so the operator can overrule it:

- **What I used instead.** Playwright 1.65.1 in headless Chromium (a real browser) for every capture at 360, 768 and 1280, and a Node script on the same pixels (pngjs from Playwright's own bundle) for the diff, aligned diff, side-by-side and crops. The Playwright library expects Chromium revision 1255; the newest installed was 1248, used by path. This meets what the rule is for (a rendered, pixel-level, three-viewport comparison, not prose). It does not meet its letter.
- **What was not exercised.** Both forms were opened with a full page load. Arriving through in-app navigation (the path U covers) was not.
- **If the operator holds that the named tools are the requirement,** treat the visual result below as unaudited and re-run S where they exist. Nothing below depends on the visual result except the "UI/UX match" and "Visual regression" rows.

**No reference exists for this story.** handoff-A.md says Wireframe: N/A, and there is no preview or design-spec slice (the change adds two controls to existing forms). The reference is the same two forms built from the commit before the change (4b0dd31); live is HEAD. Both were built from `git archive` copies in a scratch directory, so the worktree was not touched.

**No U phase ran.** There is no handoff-U.md and no U commit between a-dup and this phase. The rendered checks below are S's, not U's walkthrough.

## Visual diff results (visual / web projects only)

Capture: light theme, the page grown until nothing scrolls so one image holds the whole form, answers for `/api/v1` from each tree's own recorded fixtures, clock fixed at the recording time. "Whole page" is the plain count of differing pixels (what `compare -metric AE` reports, with the shorter reference padded). It is large only because the two new rows push everything below them down. "Unexplained after alignment" compares rows above the new rows with the same rows, and rows below with the reference shifted up by the height the new rows add, with a 48/255 per-channel tolerance and a one-row search (so sub-pixel text and corner anti-aliasing does not count).

| Form | Viewport | Whole-page pixels different | Whole-page delta | Pixels in the new rows | Unexplained after alignment | Diff PNG | Composite |
|---|---|---|---|---|---|---|---|
| New pool | 360 | 108,332 | 9.84% | 79,560 | 0 | `screenshots/cycle-1/t3-new-pool-360-diff-20261210.png` | `…-360-composite-20261210.png` |
| New pool | 768 | 173,943 | 9.55% | 123,648 | 0 | `…-768-diff-…` | `…-768-composite-…` |
| New pool | 1280 | 282,359 | 9.23% | 165,508 | 0 | `…-1280-diff-…` | `…-1280-composite-…` |
| Pool settings | 360 | 193,808 | 11.38% | 79,560 | 0 | `t3-pool-settings-360-diff-20261210.png` | `…-360-composite-…` |
| Pool settings | 768 | 271,770 | 10.01% | 123,648 | 0 | `…-768-diff-…` | `…-768-composite-…` |
| Pool settings | 1280 | 380,140 | 8.36% | 165,508 | 0 | `…-1280-diff-…` | `…-1280-composite-…` |

The aligned diffs are `t3-<page>-<width>-aligned-diff-20261210.png`; the crops of the new rows are `t3-<page>-autoscaling-<width>-crop-20261210.png` (and `-live-crop-`). The report has a wipe comparator for each of the six.

All six whole-page figures are above the 5% line, which presumes REWORK unless every contributing section is documented and justified. The contributors are exactly two, and both are justified:

1. **The two new rows** (the "Choose first" and "Choose last" switches, `SettingsRow` with `Switch`). The brief requires them (Web, item 9) and F's handoff lists them.
2. **Everything under them shifts down** by 162 px (768, 1280) or 222 px (360). A shift is not a different layout: after alignment, 0 pixels are unexplained, on both forms at all three widths.

### Per-section delta description

- **Above the new rows** (header, targets, runner definition, capacity, the first Autoscaling rows): MATCH at all six.
- **Autoscaling, new rows:** DELTA, intended. Two rows at the end of the section, each with a title, a grey description and an off switch on the right, built like the "Autoscale from queued jobs" row above them (same title weight, same dividers). At 360 the descriptions wrap (the "Choose last" text takes four lines) and the rows are 221 px tall; at 768 and 1280 they are 161 px. Nothing scrolls sideways at 360 (`scrollWidth` 360).
- **Below the new rows** (end of the section, the rest of the form, the action bar): MATCH once shifted.

### Rendered checks beyond the diff

- **Phone checks.** The project's own `tests/a11y/mobile.spec.ts` for the two routes (`runner-pools.new` and `runner-pools.$poolId.settings`), run from a scratch copy of HEAD at 360 and 390 px, light and dark: 8 passed. It covers sideways scrolling, target sizes, text size and clipped text.
- **axe** (WCAG 2.0 to 2.2 A and AA) on both forms at 360 and 1280, before and after: the same single finding (`label-content-name-mismatch`, 1 node at 360, 2 at 1280) in both trees. The new switches add none.
- **Controls in the real browser (live build, 1280):**
  - Each switch is found once by role and name ("Choose first", "Choose last").
  - Space on a focused switch turns it on.
  - Both on, then Save: no request is sent, and the callout reads "Could not save / A pool can't be both Choose first and Choose last."
  - Choose first on and Choose last off, then Save: the PUT carries `chooseFirst: true, chooseLast: false`.
  - Save without touching either switch: the PUT is sent and carries neither field, so the server keeps the stored values (this is the form deviation judged below).
- The switches are the app's usual 30 by 18 px `Switch`; that size is not new.

## Spec compliance

The spec is the amended brief (issue #310 plus the 2026-12-10 amendment). A's findings 1 to 8 are rulings on it, as handoff-A.md and the brief's notes direct.

| Requirement | Checked | Compliant |
|---|---|---|
| Storage: migration adds `choose_first`, `choose_last` (`INTEGER NOT NULL DEFAULT 0`) with `CHECK (NOT (choose_first AND choose_last))`, no rebuild, no data migration | `migrations/0054_runner_pool_choose_order.sql` is two `ADD COLUMN` lines; the CHECK is on the second; `fleet_schema` (17) pins the clauses and that existing rows are 0; test 2 shows the DB refusing both | YES |
| API 1: `UpdateRunnerPool` takes `Option<bool>`; a PUT that leaves them out keeps the stored values | `models.rs`; the merge `unwrap_or(pool.choose_*)` in `update_runner_pool`; `pool_choice` test 3 (a body built without them keeps `true/false`) | YES |
| API 2: both-true checked on the merged value, after `pool_access`, next to the `run_untagged` merge, 400 with the message, no change, never a DB 500 | `resources.rs` (read in context); test 3: stored first plus `{chooseLast: true}` gives 400 with the message and the pool is unchanged | YES |
| API 3: create takes `#[serde(default)] bool`; the check is in `CreateRunnerPool::validate`; both in the INSERT and the `runner_pool.created` audit | `models.rs` (`validate_pool_choice` first in `validate`), INSERT and audit in `resources.rs`; unit test and test 2 | YES |
| API 4: `PoolAccess`, its SELECT and the detail JSON carry both | `resources.rs`; `choice()` in test 2 | YES |
| API 5: the separate list SELECT and its `json!` carry both | `resources.rs` (`p.choose_first,p.choose_last`, `chooseFirst`/`chooseLast`); `listed_choice()` in test 2 and the token test | YES |
| API 6: the UPDATE writes the resolved values; `runner_pool.updated` records them; no `runtime_changed`, no roll | UPDATE SQL and audit; `runtime_changed` expression untouched in the diff; test 3: `rollingReplacement: false`, `configurationVersion` unchanged | YES |
| API 7: OpenAPI describes both on list GET, detail GET, POST, PUT (default false, the 400, PUT keeps what it leaves out); `validate:openapi` passes | Read all four descriptions; they cover each of those points; `the_openapi_spec_describes_both_choices_on_every_pool_operation` passes; T and F report valid, 71 warnings as at the base | YES |
| API 8: `docs/fleet-api.md` ("Runner pools with a token") and `docs/fleet-automation.md` (the pool PUT section) cover both and how to set them with a `pools:manage` token | Read both diffs: a paragraph in "Runner pools with a token", a GET, `jq`, PUT example in "Manage runner pools" (it uses the existing "read the pool and send it back" pattern, and the detail GET's `labels` are the additional labels, so the round trip works) | YES |
| API 9: zod create and update schemas, the types in `runner-pools.functions.ts`, `tests/a11y/api-fixtures.json`, two controls in Autoscaling that refuse both with the same message | `schemas.ts` (create `.default(false)`, update `.optional()`, one `validateChoice`); `RunnerPoolDetail`; fixtures (detail and admin list); rendered in both forms; refusal seen in the browser | YES (see the form-send judgement below) |
| Order at every site: tier first (first-marked, unmarked, last-marked), then today's tie-break; grep for every site | One exported macro `pool_choice_tier!` is the first pool key in the webhook scaler (`webhooks.rs`), `github_job_candidates` and `gitlab_job_candidates` (`autoscaling.rs`), and the reconciler's `load_pools`. I re-ran the grep: the remaining `ORDER BY … created_at` and `sort_by` hits are display lists, lookups or placements (A finding 7). I read `fleet/placement.rs:69` and `fleet/admission.rs` (`turn`): neither chooses a pool for a job | YES |
| Scale-down runs the other way (last-marked pools shed idle runners first, to `max(min_count, busy + owned queued)` after the existing idle timeout, even with a runner busy; other pools unchanged) | `maybe_scale_down` read in full: a last-marked pool skips the busy and queued guards, keeps the idle check, and lowers `desired_count` to `scale_up_target(min, busy, owned, factor, max)`; every other pool keeps `min_count` and both guards. See the A-ruled departure under Advisory notes | YES, as A ruled |
| AC1 validation and API surface | tests 1 to 3 and the token test cover each bullet (both-true on create and PUT; merged case; omitted keeps; several pools share either; list and detail round trip; `pools:manage` PUT and `pools:read` GET; resolved audits; no roll) | YES |
| AC2 webhook scaler, three tiers | `a_queued_job_raises_a_choose_first_pool_before_unmarked_and_choose_last_pools`: the first-marked pool created last is raised; with it paused the unmarked pool is raised, not the older last-marked one. Read as A finding 2 rules (order only; no fall-through at max, which would be a second ownership rule). Overflow past a full pool is ownership's and the reconciler's, as today | YES, as A ruled |
| AC3 queued-job ownership, GitHub and GitLab | three core tests (tiers with overflow, tier against scope, GitLab); the GitLab test was repaired by T so it fails under a tier mutation | YES |
| AC4 reconciler scale-up | `the_reconciler_takes_pools_in_choose_order_and_scales_up_the_first_with_room` | YES |
| AC5 scale-down | `only_a_choose_last_pool_sheds_idle_runners_to_its_own_demand_while_one_is_busy`: nothing within the delay; after it, `last` drops to 3 (1 busy + 1 owned × factor 2) while `plain` and `first` keep 4; one audit naming `last` | YES, as A ruled |
| AC6 default unchanged | the diff of existing tests is compile-only fields and test-literal additions; with every pool unmarked the tier is a constant; the whole workspace passes (T) | YES |
| AC7 UI | five web tests, plus the rendered checks above | YES |
| AC8 docs | read: fields, defaults, the 400, keep-when-left-out, the three tiers and tie-breaks, the sites, that GitHub picks among online runners so Choose-last pools drain first, the scale-down rule and its idle-clock note, and that admission is not pool choice | YES |
| AC9 checks | reported clean by F and reproduced by T (fmt, clippy 1.98.1 with `-A clippy::unused_async_trait_impl`, workspace tests with the one timing flake, lint, `npm test`, `validate:openapi`). Not repeated here | YES (T) |

**Judgements I made on departures from the letter of the spec:**

1. **The form sends the pair only when the operator changes it** (`poolChoicePayload`), where A finding 6 said "the form always sends both" and AC7 says the form "sends them on create and on update". I accept it. On create the POST always carries both (the zod defaults). On update, a changed choice sends both values, and an untouched pair is left out, so the API keeps the stored values: that is the brief's own rule ("the web form must never silently clear them"), and it also avoids overwriting a change made by someone else. Always sending would break six frozen #145 payload tests, whose header forbids editing them (evidence.md). I saw all three behaviours in the browser (above).
2. **A finding 3 (last-marked pools shed whether or not a first-marked pool overlaps).** See Advisory notes. The brief delegates this choice to the architecture review, so I do not overrule it.
3. **AC2 at the webhook** is read as order only, as A finding 2 rules. End to end the overflow reaches the next tier through ownership and the reconciler, so the AC's "scaled only when …" holds as a necessary condition.

## Test-quality audit (`testing/test-quality.md` §7)

Per test, against the four per-test conditions:

| Test | One behaviour | Fails for the right reason | Cheapest tier, not duplicated | Behavioural |
|---|---|---|---|---|
| `models` `a_pool_cannot_be_both_…` | the exclusivity rule and its message | yes (T's probe: `Ok(())` without the helper) | unit, the cheapest place | yes |
| `autoscaling` tiers and overflow; tier against scope | ownership order by tier, overflow by room; tier above scope | yes (T's mutation of the macro fails them) | DB integration on the existing fixture; the two pin different keys of one `ORDER BY` | yes |
| `autoscaling_gitlab_tests` GitLab twin | the same on GitLab's separate query | yes after T's repair (it now fails under the same mutation) | needed: a different SQL site | yes |
| `webhooks` `a_queued_job_raises_…` | the webhook's own `ORDER BY` | yes (T's probe) | integration through `process_workflow_job` | yes |
| reconciler order and scale-up | `load_pools` order and `maybe_scale_up` by tier | yes | calls the reconciler's own functions; part (c) re-touches the overflow that the core test owns, but through the reconciler's use of it | yes |
| reconciler scale-down | the last-marked drain rule, and that the others keep today's guard | yes (target 3 against 4) | integration on `maybe_scale_down` | yes |
| `pool_choice` create, PUT, OpenAPI; `token_access` | create/list/detail/audit/CHECK; the merged check, keep-when-left-out, no roll; the spec describes both; token scopes | yes (T's probes: no CHECK, a body-only check) | integration through the real API binary; one fixture shared per test | yes |
| `tests/runner-pool-choose-order.test.ts` (5) | switches shown in Autoscaling; sent values; both-on refusal | yes (T's probe: no zod refine) | rendered routes | yes |
| `fleet_schema` (existing, extended) | the two columns, existing rows 0, the CHECK text | yes | the existing migration-safety tier | pins the DDL clause text, as the file already does for 0050 and 0053 |

Per suite: 11 new Rust tests and 5 web cases for a feature that touches migration, create, PUT, two GETs, audits, OpenAPI, four ordering sites, scale-down and two forms is proportionate. I found no assertion-free, tautological, unreachable-outcome, snapshot or coverage-padding test. Findings, none of which I weigh as a "delete or merge" gate failure:

- `a_new_pool_stores_its_choice_returns_it_and_audits_it_but_never_both` and `an_edit_keeps_a_choice_it_leaves_out_and_refuses_both_after_merging` each bundle four to five checks, so their names do not name one behaviour. Each assertion carries its own message, and one real-API fixture each costs less than splitting. Not worth a rework cycle.
- The OpenAPI test is a presence check (`contains("chooseFirst")`). It can fail for the right reason, and it guards a docs requirement that has no other check. Keep.
- The message text is asserted in the unit test and again in the HTTP tests. The unit test owns the rule; the HTTP tests own the wiring (400 and nothing stored). Optional trim, not required.

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | Same shape as `runUntagged`: `#[serde(default)] bool` on create, `Option<bool>` on update, merged before use, audited, in detail and list. One message helper shared by both paths. |
| Error handling | PASS | Both-true is a 400 with the message on create and PUT, judged on the merged values, nothing changes; the DB CHECK is a backstop and is never the path. The merged check runs after `assert_pool_admin` (as the brief places it), so a non-admin gets 403 before 400. |
| UI/UX match to spec | PASS | Two `Switch` rows in the Autoscaling section of both forms, the same primitive and row as "Autoscale from queued jobs"; the refusal appears in each form's existing Callout; verified rendered at three widths. |
| Accessibility | PASS | Accessible names, keyboard toggling and axe checked; the switch size is the app's existing one. |
| Architecture gate | PASS | A: PASS (plan) and PASS (diff); no quality finding conflicts with either verdict. |
| Code organization | PASS | One exported SQL macro beside `pool_room!`, one validation helper, a first `ORDER BY` key at each site, no Rust re-sort, no second label matcher, no new module. |
| Security | PASS | No new auth surface. The existing `pools:manage` and `pools:read` scopes carry the fields (token test); audits record the resolved values; no secrets. |
| Performance | PASS | Ordering stays in SQL. A last-marked pool now runs `assigned_queued_jobs` (a full ownership pass, as every other pool already did at that point) after the idle check, so a busy last-marked pool within its delay costs nothing extra. |
| Visual regression | PASS (see the deviation note) | Zero unexplained pixels after alignment, both forms, three widths; project phone checks and axe unchanged. |
| Naming consistency | PASS | `chooseFirst`/`chooseLast`, `choose_first`/`choose_last`, "Choose first"/"Choose last" throughout; the message is word for word. |
| Test quality (`testing/test-quality.md` §7) | PASS | Table above; advisories only. |

## Scope check

F delivered the brief's scope and nothing outside it: 14 production and doc files, on top of T's tests and fixture edits. Not changed, and judged not to be pool choice (A finding 7): fleet admission (`fleet/admission.rs`, which takes turns per pool so one busy pool cannot starve the others), `fleet/health_live.rs:511` (a display sort by queued count), `webhooks/gitlab.rs:224` (connection by secret), `webhooks.rs:476` and `oauth.rs:624` (installation lookup), `fleet/placement.rs:69/101` (placements) and `resources.rs:3746` (a list of names). No under-delivery against the brief or its ACs. The list-item TS type (`RunnerPool` in `operations.functions.ts`) was not extended; the brief names only `runner-pools.functions.ts`, and nothing in the UI reads the fields from the list.

## Verdict

PASS — all acceptance criteria met, spec-compliant (with the two A-ruled readings above), quality acceptable. Ready for O to commit.

## Advisory notes

None of these blocks the commit.

1. **A finding 3 departs from the Design's "Unchanged pools" bullet, and the PR must say so.** The brief says a pool "that is not last-marked, or has no overlapping first-marked pool, behaves exactly as today". As built, a last-marked pool lowers its target to its own demand after its idle delay whether or not a first-marked pool overlaps it, and even while one of its runners is busy. The reason is in handoff-A.md finding 3: "overlapping" is defined against a job, and a last-marked pool's idle runners are surplus exactly when no job is queued, so a pool-to-pool check would need the second label matcher the brief forbids. The brief invited this ("take it and record why"). The cost is that a last-marked pool with no first-marked overlap also drops its idle surplus while a runner is busy. No acceptance criterion changes, a fleet with no last-marked pool is untouched, and `docs/fleet-api.md` states the rule. O should put this in the pull request body, and the operator should confirm it at review. The narrower rule needs a pool-to-pool overlap definition and a brief amendment.
2. **The pull request body** (the brief asks) should list the sites changed (webhook scaler, both ownership queries, `load_pools`, `maybe_scale_down`) and the sites judged not to be pool choice (Scope check above), and `Closes #310`.
3. **Edge, from reading the code, not run:** `maybe_scale_up` can raise a repository-scoped or multi-provider pool's target above `busy + queued × factor` for placement deficits, while a last-marked pool's scale-down target ignores them. Such a pool could shed and regrow once per idle delay while it owns queued work. The idle clock bounds the churn.
4. **No U ran.** The two forms have been rendered by S, from a full page load, never walked by U through in-app navigation. If U is meant to cover this surface, it is still owed.
5. **`Pool.choose_first` in the reconciler is unread in Rust** (`#[allow(dead_code, reason = …)]`; ordering is in SQL). The codebase has precedent (`health_live.rs:59`). A-dup flagged it as a minor smell. Dropping the field would also mean dropping it from T's `pool()` literal.
6. **CHANGELOG.** Recent feature pull requests (#297 to #304) add an "Added" line under "Unreleased", and the migration notes under "Upgrading" cover 0050 and 0052. #310 adds neither. `docs/releasing.md` says the changelog is written in the version-bump pull request, and the brief does not list it, so O decides whether to add an entry now.
7. **Artifacts.** `screenshots/cycle-1/` is about 13 MB of PNGs (44 files). O may drop the folder and the report before the pull request if the pipeline's handoff cleanup does not already.
8. **Docs, as T asked:** the AC8 prose has no automated test; I read it against the code, and each claim (tiers, tie-breaks, room rule, drain rule, idle-clock note, no roll on a choice-only change) matches what was built.
