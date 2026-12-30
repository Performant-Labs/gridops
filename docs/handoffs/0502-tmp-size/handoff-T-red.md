# Handoff-T-red: Phase 4 - Pool setting for the size of the in-memory /tmp (#502)

**Date:** 2026-12-29
**Branch:** issue-0502-tmp-size
**Brief / wireframe reviewed:** `docs/handoffs/0502-tmp-size/brief.md`, `handoff-D.md`, `wireframe.html`

## A precondition

Not confirmed from a file: the run directory holds no `handoff-A.md`, and the "Approval" section of `handoff-D.md` is empty. I started
because the workflow started this phase. The tests follow D's recommended answers to its four open questions. If one is
answered differently, see "What changes if a default is rejected".

## Tests authored

| Test | File | Pins | Tier |
|---|---|---|---|
| `a_pools_in_memory_tmp_size_is_1024_until_set_and_kept_when_left_out` (new) | `crates/gridops-core/tests/fleet_in_memory_tmp.rs` | AC1, AC2, AC3: 1024 when never set, stored, kept when left out (also while off). The platform revision moves only when the size changes. A kept 2048 does not block a save with the option off and 1024 MiB of memory. `config_json` gains no key. | integration, real migrated database |
| `an_in_memory_tmp_size_of_zero_or_over_half_the_memory_is_refused` (new) | same | AC4, AC6: 0 is refused (option on or off), so are over half and lowering memory under twice the kept size. A refused save changes nothing. 512 on 1024 MiB is accepted. | integration |
| `an_in_memory_tmp_is_sent_only_to_an_agent_that_declared_it` (extended: cases 4 and 5) | `crates/gridops-core/src/fleet/admission_tests.rs` | AC5, AC6: the command and the placement snapshot carry 2048, and 512 on a 1024 MiB runner. Cases 1 to 3 keep today's behaviour. | integration |
| `an_in_memory_tmp_size_with_no_room_left_waits_instead_of_failing_the_slice` (new) | same | AC6: admission judges the fit with the pool's own size (2048 in 2048 MiB waits with `invalid_profile`; 1024 would fit). | integration |
| `a_save_with_an_in_memory_tmp_size_that_does_not_fit_is_refused_naming_it` (renamed, extended) | `crates/gridops-api/tests/fleet_http/in_memory_tmp.rs` | AC4: 400 with `details.field` = `inMemoryTmpMib`, for 0, for over half, and when only memory is lowered. | HTTP |
| `saving_a_fleet_profile_is_recorded_in_the_audit_trail` (extended) | `crates/gridops-api/tests/fleet_http/placement.rs` | AC3, AC7: `PUT` accepts and returns the size; the audit metadata records it. | HTTP |
| `reads targets, grants and pool profiles and saves a profile with PUT` (extended) | `tests/fleet-admin-api.test.ts` | AC2, AC3: the web contract reads the size, and 1024 from a server that sends none. | unit |
| `pool settings: the in-memory /tmp` (new, 7 tests) | `tests/pool-in-memory-tmp.test.ts` | AC7 and wireframe states A to F: disabled while off and left out of the save; live limit; the typed size is sent; inline error and callout with no request in four cases; a server refusal names the size. | component (jsdom) |

`cargo` and vitest find all of these without a new entry in `scripts/rust-test-parts.mjs`.

**AC8 has no test.** A test on documentation wording would pin prose. Phase 6 checks it by reading the diff and with
`npm run validate:openapi`.

## RED confirmation

Commands (under the run's build guard):

```
cargo test --locked --no-fail-fast -p gridops-core --lib --test fleet_in_memory_tmp -- in_memory_tmp
cargo test --locked --no-fail-fast -p gridops-api --test fleet_http -- in_memory_tmp saving_a_fleet_profile
npx vitest run tests/pool-in-memory-tmp.test.ts tests/fleet-admin-api.test.ts
```

Rust: 6 failed, 4 passed (the 4 are existing tests that must stay green).

- `a_pools_in_memory_tmp_size_is_1024_...`: `assertion failed: no size was ever set, left: Null, right: 1024`
- `an_in_memory_tmp_size_of_zero_...`: `a pool's settings don't take inMemoryTmpMib: unknown field inMemoryTmpMib`
- `an_in_memory_tmp_is_sent_only_...`: `option on: true, size saved: Some(2048), agent declared it: true: unknown field inMemoryTmpMib`
  (cases 1 to 3 passed before it)
- `an_in_memory_tmp_size_with_no_room_left_...`: `a pool can't set the size: unknown field inMemoryTmpMib`
- `a_save_with_an_in_memory_tmp_size_...`: `only the memory is lowered: left: "inMemoryTmp", right: "inMemoryTmpMib"`
- `saving_a_fleet_profile_...`: `left: 400, right: 200` (the save with a size is refused)

Web: 8 failed, 4 passed (existing tests in `fleet-admin-api.test.ts`).

- `reads targets, grants and pool profiles ...`: `FleetRequestError: Fleet returned an invalid response` (the strict schema refuses the size)
- `shows the size disabled while it is off ...`: `No "In-memory /tmp" switch`
- the other six: `the section takes the server's settings: expected ... not to contain 'Couldn't load fleet settings'` (same strict schema)

"Unknown field" is the feature missing, not a setup error: the settings input refuses fields it does not have.

**Checked that the tests can pass.** Many of them stop at that first missing field, so their later assertions had not run. I sketched the
feature in a scratch copy outside the worktree and ran the same tests there: all passed, as did
`a_pool_being_deleted_refuses_new_fleet_settings` and `tests/builtin-runner-host.test.ts`. Nothing of the sketch is in the worktree.

`cargo fmt --check`, `cargo clippy` (`gridops-core`, `gridops-api`, all targets) and ESLint on `tests` are clean. `tsc` reports no error in
`tests/`. Its errors under `src/routes` come from the generated, git-ignored `src/routeTree.gen.ts`, which this worktree lacks until
`vite build` runs.

## Notes for F

- API field: `inMemoryTmpMib`, optional in the request, always returned.
- The size must not go into the profile's `config_json`: an older API refuses unknown keys there, so it would break a rollback.
- A change of only the size must move the platform's revision; the same size again must not.
- The web tests find the controls by the switch's `aria-label` "In-memory /tmp" and the row labels "/tmp size" and "Memory per runner"
  (`htmlFor` to the input), and use the wireframe's exact copy.
- Not pinned: a size over half sent while the option is off (D: accepted), and `inMemoryTmpMib: null` in the audit entry when left out.
- The renamed test changes a documented response: a refusal for lack of memory named `inMemoryTmp`, and now names `inMemoryTmpMib`.

## What changes if a default is rejected

- No switch on the screen: most of `tests/pool-in-memory-tmp.test.ts`.
- Refusal keeps naming `inMemoryTmp`: the API refusal test and the last web test.
- The size is checked also while off: the "off" steps of the first core test and web state A.

## Ready for F

RED is valid. F may implement against these tests.
