# [#448](https://github.com/Performant-Labs/gridops/issues/448) A runner whose registration GitHub neither shows nor removes keeps its machine's capacity

- Title (Conventional Commit): feat(fleet): show the runners that keep a place GitHub gives no answer about, with the steps to clear one by hand
- Closes (PR body): #448
- Rigor: in-session
- UI surface: yes (the pool's page and the runner's row in the console)

The issue body follows, verbatim; it is the spec. The decision and the design are at the end.

Left over from #434.

## What happens today

This describes GridOps once both parts of #434 are merged. Part 1 is #447, part 2 follows it.

When GitHub gives no answer about an idle machine runner for 10 minutes, its place stops counting as room for a run, so another pool can take the jobs. GridOps then asks GitHub about once a minute to remove the runner's registration. GitHub refuses that while the runner has a job, so a removal proves it idle, and only then does GridOps remove the runner.

If GitHub also refuses the removal, answers 404 or doesn't answer, nothing is proved and the runner stays. **It keeps its container and its machine's capacity until GitHub answers or somebody removes it.** The likely case is a suspended App installation. A runner without a known GitHub id (a persistent one before its first job) isn't tried at all.

No job is lost and no run waits for that place. The cost is the capacity of one runner on that machine, for as long as it lasts.

## Why a check on the machine isn't simply the answer

The agent could look for a job process in the container, but that isn't proof. A runner can have accepted a job from GitHub a moment before the job's process exists. Freezing the container before looking doesn't change that: it freezes the same moment, and the container looks idle. Stopping it then loses the job.

A freeze would also have to end by itself when the agent crashes or loses the server, or it would stall a job that does run.

## How to spot one by hand

- The pool's Events show `runner.github_unanswered_limit`, with the runner's name and the last error, and no later `runner.github_answered` for that runner.
- The reconciler's log says "GitHub gives no answer about a fleet runner: limit reached", and then about once a minute "GitHub did not remove the registration of a fleet runner it gives no answer about; keeping the runner", or that it did not say so in time.

## How to clear it by hand

1. Check that the runner has no job: its output in GridOps, or the repository's Actions page on GitHub. GridOps can't tell.
2. If the installation is suspended, end the suspension if you want the runner back. Its place counts again at the next answer.
3. Otherwise use **Delete runner** in the runner's menu. This works while GitHub fails, and GridOps tries to remove the registration again later. **It also stops a job that is running.**

## Possible ways forward

- The runner itself says that it is idle and takes no more jobs, so that the machine can stop it without a gap.
- Two signs together: no job process, and no "Running job" line in the runner's output since it last listened, both unchanged for some time. This makes the gap smaller but doesn't close it.
- Leave it, and only make such runners easier to see in the console.

## Decision: the third way, "make such runners easier to see" (from the order)

The issue lists three ways forward. This story builds the third, and only the third. Nothing stops, freezes or removes a runner by itself: the issue's own section "Why a check on the machine isn't simply the answer" shows that no sign on the machine proves a runner idle (a runner can have accepted a job from GitHub a moment before its process exists, and freezing the container looks at the same moment). The first two ways are therefore not built, and this story says why in the runbook; the issue is closed by this story because its remaining text (how to spot one, how to clear one) becomes what the product shows and says.

## What to build

"Silent runner" below means a runner that the SQL rule `github_gives_no_answer!` (crates/gridops-core/src/per_run.rs, #434) already marks: the reconciler recorded `runner.github_unanswered_limit` for it and no later `runner.github_answered`. Use that rule; do not restate it. A silent runner **holds a place** when it is idle, in service, and its placement still holds a capacity allocation that is not released (the rows `RUNNERS_BY_MACHINE` in crates/gridops-core/src/fleet/limits.rs reads).

1. **Core read** (crates/gridops-core/src/fleet/limits.rs, beside `runners_without_place`): for a pool, how many silent runners hold a place, and since when: the earliest `runner.github_unanswered_limit` event of those runners that has no later `runner.github_answered`. Read only; changes no row; no migration.
2. **The capacity answer** (`GET /api/v1/fleet/pools/{pool}/capacity`, crates/gridops-api/src/fleet/profiles.rs): a new field `silentRunners` with the number of places they hold and the time (milliseconds, as the answer's other times) of the earliest mark, `null` for the time when there is none. The field is present on every pool, with 0 when there is none. Additive: no existing field changes its meaning. It appears in docs/fleet-api.md beside `runnersWithoutPlace` and `emptyPlaces`. A failed read of it must not fail the answer: follow how `emptyPlaces` is `null` when it could not be read, and document it the same way.
3. **The runners list**: a silent runner that holds a place says so in the runner listing the console reads (a boolean per runner, and the mark's time), so that the row can show it.
4. **Console**:
   - The pool's page (src/features/fleet/fleet-profile-section.tsx, the capacity section that already shows `runnersWithoutPlace`, see src/features/fleet/runner-limit.ts) says, when the count is above 0, how many places such runners hold and since when, in the operator's words (not the event's name), and gives the steps to clear one by hand next to it.
   - The runner's row and its details panel (src/features/runners/runner-row.tsx) show that GitHub gives no answer about the runner and that its place is held, with the same steps. The row's existing **Delete runner** stays as it is; its menu entry or the steps beside it say that it also stops a job that is running.
   - The pool's Events (src/features/runner-pools/pool-events.tsx) show `runner.github_unanswered_limit` and `runner.github_answered` in words and, for the first, a line saying that the runner keeps its place until GitHub answers or it is removed, with a link to the steps. The reconciler's event messages are not changed (see "Keep away from").
5. **The steps by hand**, exactly the issue's three (check there is no job; end the suspension if you want the runner back; otherwise Delete runner, which works while GitHub fails, GridOps tries the registration again later, and which also stops a running job), one text, used by the console and by docs/per-run-runners.md (the section that already describes the 5- and 10-minute rows). The runbook also says how to spot one (the Events, the reconciler's log line) and why nothing clears it automatically (the issue's reasons, in short).

## Done when

- [ ] A pool with silent runners that hold places: the capacity answer names the count and the earliest time; a pool without them says 0 and `null`.
- [ ] A silent runner that does not hold a place (released, or gone) is not counted; a runner that is marked and then answered (`runner.github_answered`) is not counted; a busy runner is not counted.
- [ ] The runners list marks the silent runners, and only those.
- [ ] The console shows the count and the time on the pool's page, the mark on the row and the details, the words in the Events, and the steps; each by a test, and headless Playwright evidence of the screens (an accepted kind of UI evidence).
- [ ] Nothing stops or removes a runner by itself and no job can be lost by this change: a test that the new reads change no row, and that no code path of the story sends a command to a machine.
- [ ] docs/fleet-api.md and docs/per-run-runners.md say it; CHANGELOG.md has one entry under Unreleased, in its own line.
- [ ] No existing capacity, room or scheduling rule changes (the tests of #409, #432, #434, #437 and #453 stay green untouched).

## Keep away from (other stories are working there)

- `crates/gridops-reconciler/**` (the order of waiting jobs, #477): no change there, so the event messages stay as they are.
- `crates/gridops-api/src/fleet/mod.rs`, the fleet health files (`health*.rs`, `crates/gridops-core/src/fleet_health/**`) and the API token form and rights (`api_tokens.rs`, `src/features/fleet/api-token-form.ts`) (#505). If a route or a type registration in `mod.rs` cannot be avoided, say which line, and make it one line.
- `docs/fleet-api.md`, `docs/fleet-automation.md` and `CHANGELOG.md` are also touched by #505: add your own section and your own line, change no line of theirs.

## Notes for the implementor

- GridOps is a public repository: in every file, commit message, test name, handoff and comment use neutral words; no name of a machine, a person or an address. Use made-up names in tests (`pool-a`, `machine-1`).
- Nothing goes live from this: no call to a live server that changes anything, no real token. Nothing runs on a Mac.
- Test first. Use the fleet test fixtures the neighbouring tests use (the #434 tests in crates/gridops-core/tests/fleet_queue_eligibility.rs and crates/gridops-reconciler/src/idle_eviction_tests/unanswered_runners.rs show how a silent runner is made, with the events written directly). Fixed clock values, no sleeping.
- Long suites: targeted test binaries only; CI runs the rest. Probes, outputs and screenshots go in the stage's own temp dir only.
- What you notice that is outside this story goes in one line of the report; open no new issue.
