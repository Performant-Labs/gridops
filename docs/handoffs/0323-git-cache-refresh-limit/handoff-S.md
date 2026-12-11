# Handoff-S: Phase 8 - Bounded Git cache refresh on the request path (#323)

**Date:** 2026-12-10
**Branch:** fix/323-git-cache-refresh-limit
**Issue:** #323
**Handoff-T reviewed:** docs/handoffs/0323-git-cache-refresh-limit/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0323-git-cache-refresh-limit/handoff-A.md (plan) and handoff-A-dup.md (anti-duplication)
**Handoff-F reviewed:** docs/handoffs/0323-git-cache-refresh-limit/handoff-F.md
**Operator-facing report:** not applicable (no visual surface)
**Spec read:** `docs/handoffs/0323-git-cache-refresh-limit/brief.md`, which carries the issue body verbatim. Diff audited: `1e860a3..HEAD` (b0df4a0). `git diff master...HEAD` is far larger because the local `master` ref is behind; it is not this story's diff.

## A precondition
Confirmed. A returned PASS on the plan (0 block, 14 warn) and A-dup returned PASS on the diff (0 block, 5 warn, none a parallel path).

## T precondition
Confirmed. T-green reports "Blocking issues: None". Tier 1 and Tier 2 passed; the one unrelated `gridops-core` lock-timing test that flaked under full-workspace load is recorded there (crate untouched by this change).

## Browser-tool and visual-diff-tool preconditions
Not applicable. The change is a Rust crate (`gridops-host-agent`'s Git cache) and a docs section. There is no rendered surface, so no visual diff, no HTML report and no CANNOT-AUDIT.

## Spec / source-of-truth sanity check
No defect that warrants ADVISORY-HOLD. Two spec features are worth knowing, both already named by A and honoured by F:

- Design item 1's "serve the existing mirror's objects so the client fetches only the missing tip" has no seam in a stateless protocol v2 fetch (A finding 5). The spec itself says "where the protocol allows it" and names pass-through as the correct fallback, so F building nothing for it is compliant.
- Design item 4's "agent's GitHub App installation token if the cache has one" has no referent: the agent holds no such token (A finding 10). The spec's own fallback ("no usable credential: skipped for that mirror and logged once") is what was built. **Consequence for O:** warm-up warms public repositories only. The private aftersight repository from the incident is not warmed; items 1 and 2 bound its jobs.

## Independent verification I ran

All commands ran through the run's build environment and process guard, on git 2.53.0 (host `host-c`). I changed no tracked file; `git status` is clean.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | exit 0, no warnings |
| `cargo test -p gridops-host-agent --locked --test git_cache` | `35 passed; 0 failed` (10.5 s). T has 4 runs on 2.53 and 1 on 2.43.0 (ubuntu:24.04) at 35/35; F has 5 of 5 on a scratch copy. I did not repeat the 2.43 container run and rely on T's recorded result for it. |
| **Mutation 1** (scratch copy of HEAD under `/tmp`, removed): delete the `locks.failed` check in `Store::ready` (AC3) | `a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit` FAILS on its own assertion: "the second job got no answer within 5s of its refresh failing (the limit is 30s)" |
| **Mutation 2**: warm-up failure wait ignores the failure count (no backoff) (AC4) | `warm_up_failures_back_off_and_a_success_resets_the_backoff` FAILS: "the warm-up after the third failure in a row came 699ms after it ... for a 400ms interval: no backoff" |
| **Mutation 3**: `job_uses` stops dropping a mirror after the window (AC4) | `a_mirror_no_job_used_within_the_window_is_not_refreshed` FAILS: "the cache sent GitHub 16 request(s) for the mirror between 4.8s and 8.8s after the job's last use, past the 3s window" |
| T's mutation (`Store::within` made unbounded, in handoff-T-green) | fails all three limit tests on their own assertions |

These three, with T's, mean the bounded wait (AC1, AC2), failure-is-immediate (AC3) and warm-up window and backoff (AC4) each trip on the behaviour they name, for the right reason. Scratch lived in `/tmp/s323-mut-*`, removed in a call of its own; the worktree was never edited.

## Spec compliance

| Spec item | Where | Compliant |
|---|---|---|
| **1. Bounded refresh on the request path** | `Store::ready` sets one deadline (`began + request_limit`) and bounds every wait on the mirror with `within(deadline, ...)`: the first shared-lock read, the `refresh` mutex, the second shared-lock read and the refresh task's join. Past it: `NotReady::OverLimit` / `Busy` -> `Declined` -> `pass_through`, as for a miss. Default 60 s, clamped to `REFRESH_TIMEOUT`. | YES |
| **1. The refresh is not cancelled at the limit** | The refresh runs in its own `tokio::spawn`; dropping the `JoinHandle` detaches it, never aborts it. It keeps `REFRESH_TIMEOUT`. T's AC1 test releases the hold and shows the mirror gets the commit in the background and the next job is served with no second refresh. | YES |
| **1. Serve the mirror's objects so the client fetches only the tip** | Not built (no seam; A finding 5). The docs say a job past the limit gets all of its answer from GitHub. | YES (spec's own "where the protocol allows it") |
| **2. No request waits on another's refresh past the limit, `--unshallow` included** | The same deadline covers the `refresh` mutex, so a job queued behind any refresh (a job's, a warm-up's, an `--unshallow`) waits at most the limit. `two_fetches_waiting_on_one_held_refresh_...` shows both answered in time and `stalled() == 1` (one refresh). | YES |
| **3. Why a one-commit refresh takes 245 s** | **Not delivered.** No measurement; no change to the refresh fetch. A guard test pins what holds today (v2, exact want, `--no-tags`, no `ls-refs`, no tag sweep). F could not measure on the lossy host and had no `tc netem`. | **NO** (see Scope check) |
| **4. Warm-up: recently used mirrors, every `warm_interval` plus jitter** | `warm.rs` ticks at a quarter of the interval and warms each mirror a job used within the window; jitter is up to a quarter of the wait; default 180 s / 3600 s. | YES |
| **4. Refreshes the default branch and the refs jobs fetched, incremental, no depth** | A credential-less v2 `ls-refs` (`ref-prefix HEAD`, `refs/heads/`, so no pull-request refs) through the proxy's client; `Store::warm` fetches only the tips the mirror lacks, for `HEAD` and the branches whose tip a job asked for in the window, through `refresh(..., By::Warm)`: depth 1 while shallow, incremental once whole. F's reason for not using `git ls-remote` (it sends no `ref-prefix`) is sound and recorded. | YES |
| **4. Exponential backoff to a cap (30 min), reset on success** | `super::backoff` with `BACKOFF_CAP` 30 min; the failure count resets on a success. Mutation 2 shows the test pins it. | YES |
| **4. Same per-mirror locks; never blocks a request past the limit** | `Store::warm` try-locks the `refresh` mutex (skips if one runs) and takes the shared lock with a 5 s bound; a job waiting on a warm-up is bounded by the same deadline (`a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up`). It does not touch `USED_MARKER` or the job clock, so a warm-up never keeps a mirror "used". | YES |
| **4. No token of its own; a job's credential is not kept; no usable credential: skipped and logged once** | `warm` passes `credential: None`; `By::Warm` carries none; the listing sends none. A 401, 403 or 404 marks the mirror refused: info line once, skipped until restart. The `no_token_reaches_...` test passes. | YES |
| **5. Sweep of blocking network steps** | A table in handoff-F. I checked it against the code: `client.rs` 10 s connect / 30 s total and 40 s long poll, `native.rs` 30 s metadata / 10 min archive, `docker.rs` 10 min, `helper.rs` 330 s, `runner_cache` `FETCH_TIMEOUT` 30 min, `store::git` / `REFRESH_TIMEOUT`, `Proxy::authorize` 60 s, `Proxy::list` 60 s, the proxy's 30 s connect with no total on `pass_through`. The package cache and Playwright cache make no agent-side network call (grep: no HTTP client or `Command` there). `docker pull` and the long poll are left to #318, as the brief says. The table is accurate and each "no limit" has a recorded reason. | YES (limits recorded; no code change owed) |
| **6. Visible: log and count request-path limit hits, warm-up runs and failures, per repository, with durations** | A limit hit is a warning naming the repository and the limit with a running count; refresh failure is logged inside the task, with its duration, whether or not a job waits; warm-up lines carry `{:.1}s` durations, counts "since the agent started" and the failure run; a refusal is info, once. Counts live in the `tallies` map. The host agent has no metrics surface, so log counts are the established pattern (A finding 3). All lines are listed in `docs/fleet-agent.md`. | YES |
| **AC1 Bounded wait** | `a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background`: answered within `LIMIT + MARGIN`, `same_result` as a direct fetch, the log line names the repository and the limit, the held refresh completes, the next fetch is served with no second refresh. | YES |
| **AC2 Two fetches, one refresh** | `two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit` | YES |
| **AC3 Failure is immediate** | `a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit` (limit 30 s, answered inside 5 s; the second job starts no refresh of its own) | YES |
| **AC4 Warm-up** (4 bullets) | `a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer`, `a_mirror_no_job_used_within_the_window_is_not_refreshed`, `warm_up_failures_back_off_and_a_success_resets_the_backoff`, `a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up`, plus `a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once` | YES |
| **AC5 Config** | `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` (60), `..._WARM_INTERVAL_SECS` (180), `..._WARM_WINDOW_SECS` (3600), read in `main.rs::start_git_cache` through `git_cache::seconds_setting` (warn and default on a bad value, never stops the agent) into `Config::with_*` builders; documented in the `fleet-agent.md` Settings table and Git cache section. The agent has no config file; env variables are its pattern (A finding 4). Two tests (parsing with defaults; the docs row). | YES |
| **AC6 Refresh cost** | The PR must state what item 3 found, with timings before and after, and the argument changes, each with an argument test. **Not met:** nothing was measured and no change was made. The guard test is the only artefact. | **NO** (see Scope check) |
| **AC7 Sweep** | The table above lists every step, its limit and fallback or a reason. No step needed new code, so no test is owed. The table must go into the PR body; today it is only in handoff-F. | YES for the code; PR must carry the table |
| **AC8 Checks** | fmt, clippy (CI command), git_cache 35/35 on 2.53 (mine and T's) and 2.43.0 (T). Workspace tests pass except the one unrelated `gridops-core` timing flake. | YES |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP API of ours changed. The cache's new outbound `info/refs` + `ls-refs` is protocol v2 as git sends it. |
| Error handling | PASS | A failed refresh answers every waiter at once and is logged inside the task; a warm-up failure backs off; a refusal is skipped; the listing is bounded by `LIST_TIMEOUT` (60 s) and 16 MiB and any parse failure is a counted warm-up failure, not a panic. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | |
| Architecture gate | PASS | A: PASS (plan) and A-dup: PASS. F extended `Store::ready` / `refresh` / `fetch`, `Locks`, the `Store` maps, the `Config` builders and `NotReady` -> `Declined`; `warm.rs` is the sibling module A allowed and holds no lock of its own. F's one deviation from A (finding 9, a hand-built `ls-refs` in place of `git ls-remote`) has a probe behind it and A-dup accepted it. No quality finding conflicts with A. |
| Code organization | PASS | Doc comments updated where statements became false (A finding 13: `store.rs`, `maintenance.rs`, `mod.rs` headers; the docs bullets). No dead code, no TODOs, no commented-out code in the diff. `unwrap`/`expect`/`panic`/`unsafe` absent (lints pass). No dependency change. |
| Security | PASS | A job's token stays in the child's environment and is dropped when its refresh ends, as before; a refresh that outlasts a request keeps it only for that refresh, which the Security bullet now says. The warm-up has no credential and never keeps a job's. A credential-less listing of a private repository returns a refusal, which leaks nothing. `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` passes. |
| Performance | PASS | No new blocking path on the request path; every added wait is bounded by the one deadline. The job clock prunes to the window on each write and read. Warm-up cost per used mirror per interval is two small requests plus a fetch of what is new. |
| Visual regression | N/A | |
| Naming consistency | PASS | `request_refresh_limit`, `warm_interval`, `warm_window` as the issue and A named them; `..._SECS` env names with unit; `Git cache:` log prefix and `{:.1}s` durations. |
| Test quality (`testing/test-quality.md` §7) | PASS | Per test: each of the 11 new tests names one behaviour, fails in isolation on its own assertion (RED table in handoff-T-red; T's and my mutations), is at the one tier that can prove it (the behaviour crosses proxy, store, a real `git` and a stand-in GitHub), and asserts effects (answer time, result equal to a direct fetch, what reached GitHub), not call counts of internals. Per suite: 8 end-to-end (AC1, AC2, AC3, AC4 x5), 2 unit (settings parse, docs row), 1 guard: proportionate for a feature story with three design items; no duplicate-signal pair (the single-job, two-job and failure tests each own a different branch of `ready`). No "delete or merge" finding. See advisory 3 and 4 on the docs-row test and wall-clock scales. |

## Scope check

F delivered design items 1, 2, 4 and 6 and AC1 to AC5 and AC8 in full. It did not deliver design item 3's measurement (AC6) and delivered item 5 as a recorded table, with no new code (AC7), which the spec allows ("or a recorded reason in the PR why it needs none").

- **AC6 is open.** I weighed REWORK. I am not returning it because (a) the brief itself says to land items 1, 2 and 6 first and "then 3, 4 and 5" for a TOP-urgency fix to a 30-minute job wait, and the incident's actual damage (the unbounded wait) is fixed by items 1 and 2; (b) the measurement the issue asks for is against the lossy host's mirrors and link, or a netem reproduction, and F had neither, so a rework round to F would most likely return the same result; (c) the argument changes AC6 would add are speculative until measured (F's note: `negotiationAlgorithm=skipping` and `--negotiation-tip` trade rounds for larger packs), and the guard test already pins the rest. The cost of that choice is that AC6 is not met, and the PR must say so.
- **For O (decision needed before the PR opens):** the brief's PR title line says `Closes #323`. Because AC6 is open, either (1) write `Refs #323` and leave the issue open for item 3, or (2) keep `Closes #323` only after filing a follow-up issue for item 3's measurement and naming it in the PR. The project's CLAUDE.md asks that the `Closes`/`Refs` in a pipeline PR body be checked; this is the reason. Note for the follow-up: on this host (`host-c`) passwordless `sudo` exists, so a netem reproduction in a dedicated network namespace may be possible; I did not try it (not S's work, and it must never touch `lo` on the host).
- **PR body must carry:** (1) AC6's honest statement: "item 3 not measured; the refresh already speaks protocol v2 with exact wants and `--no-tags` and sends no `ls-refs` (pinned by a test); no change made; follow-up #N"; (2) the AC7 sweep table from handoff-F, reproduced below; (3) the documented deviations (no partial-answer path; `ls-refs` instead of `git ls-remote`; the first shared-lock read is also under the deadline); (4) that warm-up covers public repositories only.

### AC7 table (from handoff-F, verified against the code)

| Step | Limit | Fallback / why none |
|---|---|---|
| Git cache refresh `git fetch` (request path) | `REFRESH_TIMEOUT` 60 min for the fetch; a job waits at most `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` (60 s, new) | pass-through to GitHub; the fetch carries on in the background |
| Git cache rebuild `git fetch` | `REFRESH_TIMEOUT` 60 min | runs in the background; the request goes to GitHub at once |
| Git cache warm-up listing (new) | `LIST_TIMEOUT` 60 s; 30 s connect | failure backoff; refusal: skipped until restart |
| Git cache warm-up `git fetch` (new) | `REFRESH_TIMEOUT` 60 min | failure backoff; jobs wait at most the limit |
| Git cache `Proxy::authorize` (`GET info/refs`) | `CHECK_TIMEOUT` 60 s | `Unknown`: pass-through. Runs before `ready`, so a stalled GitHub can add up to 60 s before the refresh limit starts; a follow-up candidate |
| Git cache `pass_through` | 30 s connect, no total | streams the job's own answer; the job's git owns the transfer, and a total limit would cut large clones. A follow-up could add an idle (`read_timeout`) limit |
| GridOps API (`client.rs`) | 10 s connect, 30 s total; long poll 40 s | supervisor backoff. The long poll is #318's |
| `docker pull` (prepare) and Harbor pulls (`docker.rs::docker`) | 10 min | #318's (prepare's unconditional pull); not duplicated here |
| Native runner download (`native.rs`) | 30 s metadata, 10 min archive | the job's start fails and is reported |
| Runner cache `git` fetch (`runner_cache`) | `FETCH_TIMEOUT` 30 min | cache miss: the runner downloads itself |
| Privileged helper calls (`helper.rs`) | 330 s per call | the call fails |
| Package cache, Playwright cache | no agent-side network: mounts only; the job's own tools download | none needed |

## Verdict

PASS — design items 1, 2, 4 and 6 and acceptance criteria AC1 to AC5 and AC8 are met and spec-compliant; the tests fail for the right reason without the behaviour (three further mutations of mine, plus T's), the architecture gates passed, and quality is acceptable. Ready for O to commit.

**Not met, disclosed:** AC6 (design item 3's measurement and any refresh-argument change). AC7 is met by the table above, which the PR must carry. O must settle `Closes` vs `Refs` for #323 before the PR opens (Scope check).

## Advisory notes

1. **The incident's repository is private** and warm-up has no credential, so item 4 will not warm it. Items 1 and 2 bound its jobs at 60 s. If warming private repositories matters, it needs a credential seam (a new GridOps -> agent message), which is its own story.
2. **A 403 from GitHub marks a mirror "refused" until the agent restarts** (`listable`). That follows the brief (skipped and logged once), but a transient 403 (an abuse or rate response) would turn warming off for that mirror for good. A 429 or 5xx backs off and retries. Consider counting only 401 and 404 as a refusal, or re-trying a refusal after a long interval, in a follow-up.
3. **`the_refresh_limit_and_warm_up_settings_are_documented_with_their_defaults`** greps the docs for `default 60` and so on; a reword of the table row to "defaults to 60" breaks it. It is tied to AC5's "documented in `docs/fleet-agent.md`", so I leave it; loosen the match if it ever trips.
4. **The limit and warm-up tests are wall-clock tests** at 400 ms / 3 s scales. They were stable 4 x 35/35 (T), 5 x (F, scratch copy) and 1 x (mine), but a heavily loaded CI host is where they would flake first. Treat a one-off red in them as a timing question before a logic one.
5. **`Proxy::authorize` (60 s) runs before the limit starts**, so a job's worst case through a stalled GitHub is about 120 s, not 60 s. It is bounded and falls back to pass-through; it is the first candidate for the follow-up that also covers item 3.
6. **A-dup's finding 1** (a shared `info_refs_url` helper for `authorize` and `listing`) is an optional tidy.
7. **Not covered by a test** (T and F both say so): a hung warm-up listing (bounded by `LIST_TIMEOUT`), unit tests of `protocol::ls_refs` / `listed` (exercised by the five warm-up tests), and the tidy-clock half of A finding 8. None is a blocking gap.
8. **The `gridops-core` classifier test flake** under full-workspace load is pre-existing and unrelated (#321-style timing sensitivity).
