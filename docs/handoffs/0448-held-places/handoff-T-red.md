# Handoff-T-red: Phase 4 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Brief / wireframe reviewed:** `docs/handoffs/0448-held-places/brief.md`, `docs/handoffs/0448-held-places/wireframe.html`, with handoff-D and handoff-A

## A precondition

Confirmed: A returned PASS on the plan (Phase 3). Its findings 1 to 10 are followed below.

## The contract the tests fix

Where the brief left a name open, the tests settle it:

| What | Shape |
| --- | --- |
| `GET .../pools/{pool}/capacity` | `"silentRunners": {"places": <n>, "since": <ms or null>}`; `{"places": 0, "since": null}` when there is none; the whole field `null` when it could not be read. `PUT` does not send it. |
| `GET /api/v1/runners`, each item | `"unansweredPlaceHeld": <bool>` and `"unansweredSince": <ISO string or null>`, always sent and set together (`false` and `null` when not marked) |
| Console | Reads the same names. All are optional in the `Runner` type and `.nullish()` in `poolCapacitySchema`: absent adds nothing. |

Names of Rust functions, macros, components and files are F's choice: every test goes through the HTTP answer or the rendered screen.

## Tests authored

### `crates/gridops-api/tests/fleet_http/held_places.rs` (integration, new; registered in `tests/fleet_http.rs`)

Integration, because the contract is the JSON answer, and both reads have to agree on one database.

| Test | Pins |
| --- | --- |
| `the_capacity_answer_counts_the_places_silent_runners_hold_and_since_when` | Done-when 1 and 2. Three runners hold a place, and the earliest mark without a later answer is the time. A runner with two allocations (nested resource domains) counts once. Not counted: released, gone, out of service, busy, answered, only late (the 5-minute event), unmarked, without a machine, of another pool. After an answer: 0 and `null`. |
| `the_runners_list_marks_the_silent_runners_that_hold_a_place_and_only_those` | Done-when 3, on the same runners: the exact mark and time of every listed runner |
| `silent_runners_that_cannot_be_read_are_unknown` | A failed read gives `null`, and the rest is still answered |
| `showing_silent_runners_changes_no_row_and_sends_no_machine_a_command` | Done-when 5: every row of nine tables is the same after the reads, and `host_commands` is empty |

`crates/gridops-api/tests/fleet_http/pool_capacity.rs`: the one expected `GET` body gains the field with 0 and `null` (A's finding 10). The expected `PUT` body is unchanged.

### `tests/held-places.test.ts` (jsdom, new)

| Test | Pins |
| --- | --- |
| the steps ... `are in the runbook word for word as the console shows them` | One text: `docs/per-run-runners.md` has the three steps as a numbered list, which the console tests also compare with |
| the pool's page `says that one place is held, since when, where to look and how to clear it` | A1, the link to the pool's Overview, no button in the callout, only `GET` requests, the word "silent" nowhere |
| `says how many places several hold, before the notice about empty places` | A2 and the order |
| `says that the count is unknown when it couldn't be read, and nothing when there is none or the server doesn't send it` | A3, A4 |
| the runner's row `marks a runner whose place is held, and its details say since when, where and how to clear it` | B1, B3; the steps stand above the property list |
| `tells a viewer who can't manage the runner to ask someone who can, and names no machine it doesn't know` | B3 without `canManage`; "its machine" |
| `marks only the runner the server marks, not the one beside it nor an older server's` | B5 |
| the pool's events `say in words that GitHub gives no answer and that it answers again; only the first says that the place is held` | C; the message stays as it is |
| `open the steps from the event, without opening the event's own details` | C2. A click inside the dialog must not reach the row's `onClick` either: React passes it up from a dialog rendered inside that row. |

### Browser (`tests/a11y/`, Playwright)

Only what jsdom can't see: widths, layout and the pointer.

- `held-places.spec.ts` (new): the mark shows once at 360, 700 and 1280 px, in place of the repository only at 360. On hover the badge shows its tooltip, and a click on the badge opens the details. The row's details button lies under its content, so a badge that takes the pointer must pass the click on.
- `mobile.spec.ts`: three screens with the phone checks (runners with the details open, Activity with the steps open, Settings), each at 360 and 390 px, light and dark. With `GRIDOPS_MOBILE_SHOTS=<dir>` they also save screenshots for the UI evidence.
- `held-places.ts` holds the made-up answers; `README.md` names the new spec.

## RED confirmation

API: `cargo test -p gridops-api --test fleet_http --locked -- held_places pool_capacity`: 5 failed, 2 passed (the two existing tests this story does not touch).

```
held_places::the_capacity_answer_counts_...      held_places.rs:215  left: Null  right: {"places": 3, "since": 1800000180000}
held_places::the_runners_list_marks_...          held_places.rs:272  left: every runner ("not sent", "not sent")  right: 4 runners (true, <time>), 7 (false, null)
held_places::silent_runners_that_cannot_be_...   held_places.rs:286  left: None  right: Some(Null)
held_places::showing_silent_runners_changes_...  held_places.rs:333  left: Null  right: 3
pool_capacity::a_token_reads_and_sets_...        pool_capacity.rs:55 the GET body has no "silentRunners"
```

Console: `npx vitest run`: 9 failed (all in `tests/held-places.test.ts`), 794 passed.

```
runbook steps      expected [ [2 items], [2 items], [4 items] ] to deep equally contain [ 3 items ]
pool page, one     expected '... At most 4 runners, set by its machines ...' to contain '1 place is held by a runner GitHub gives no answer about'
pool page, many    the title "3 places are held by ...": expected null not to be null
pool page, unknown expected '...' to contain 'Whether runners GitHub gives no answer about hold places is unknown right now.'
row and details    expected 'Idlepool-a-1acme/web...' to contain 'No answer from GitHub · place held'
cannot manage      expected 'pool-a-1View logs...' to contain 'it keeps its capacity on its machine until'
only the marked    expected [ false, false, false ] to deeply equal [ true, false, false ]
event titles       received "runner.github unanswered limit", "runner.github answered"
steps from event   a "How to clear it by hand" button: expected undefined to be defined
```

Browser, after a build: `npx playwright test -g "#448|mark shows|badge tells"`: 14 failed. Each waits for the mark, the title or the badge, and the rest of the page is there: "At most 4 runners", `pool-a-7f3c`, and the two events under their raw names.

Each failure is the missing behavior, not a setup error. To check that the tests can also pass, I ran them against a throwaway prototype outside the worktree: all passed (7 API, 803 console, 14 browser). Three faults put into it were each caught: busy runners counted, released places counted, allocations counted instead of runners. The prototype is not part of this change.

`cargo fmt --check`, `clippy -D warnings` on the test program, `eslint` and `tsc --noEmit` are clean. No type errors are left for F.

## Notes for F

- `npx playwright test` serves `dist/`: run `npm run build` first. `tsc` also needs the route tree that the build writes.
- If a build fails with "sccache: Failed to create temp dir", the shared sccache server points at another run's removed folder. `SCCACHE_SERVER_PORT=<free port>` in front of `cargo` starts one of your own; leave the shared one alone.
- Don't build a copy of this repository into this run's Cargo target folder. Cargo takes the copy's crates for these. This happened once in this phase; the workspace's crates were cleaned from the target folder, and the RED above is from the rebuild after it.
- Without a test, to be read at Phase 6: `docs/fleet-api.md` (the field, its `null`, and that it is not about a silent machine), the runbook's "how to spot one" and "why nothing clears it", and the `CHANGELOG.md` line.

## Ready for F

Confirmed: RED is valid. F may implement against these tests.
