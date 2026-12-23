# Handoff-F: Phase 6 - In-memory /tmp for a pool's runners (#394)

**Date:** 2026-12-22
**Branch:** issue-394-runner-tmpfs
**Issue:** #394

## What was done

A pool can set `inMemoryTmp` on its fleet profile. Its Docker runners on fleet machines then get one
`--tmpfs /tmp:rw,nosuid,nodev,exec,mode=1777,size=1024m`. It is off by default, and nothing changes while it is off.
No migration.

- `crates/gridops-core/src/fleet/protocol/agent.rs`: `ExecutionConfiguration.in_memory_tmp_mib` (left out when unset), the 1024 MiB cap, the fit rule `in_memory_tmp_fits`, and its check in the command.
- `crates/gridops-core/src/fleet/protocol/inventory.rs`: protocol version 3 and `ObservedBackend::for_protocol`.
- `crates/gridops-core/src/fleet/capabilities.rs`: `CapabilityReport.in_memory_tmp` (left out when false).
- `crates/gridops-core/src/fleet/targets.rs`: the setting is read, kept when left out, checked against the memory limit and stored in `config_json`.
- `crates/gridops-core/src/fleet/admission.rs`: sends the field only to a backend that declared it. A stored setting that doesn't fit is `invalid_profile`.
- `crates/gridops-api/src/fleet/profiles.rs`: the audit entry has `inMemoryTmp`. A refusal for lack of memory names that field.
- `crates/gridops-host-agent/src/docker.rs`: the `--tmpfs` argument and the declared capability.
- `crates/gridops-host-agent/src/supervisor.rs`: both inventories (first and refresh) drop what the session's version lacks.
- `src/features/fleet/admin-contracts.ts`: the web client accepts `inMemoryTmp`, off when missing.
- `docs/fleet-api.md`, `docs/fleet-agent.md`, `docs/openapi/gridops-v1.json`, `CHANGELOG.md`.

## Design decisions

- **Stored as a boolean in `config_json`, on every platform of the pool.** The cap stays a constant, so a stored profile can't hold another size. A new column would need a migration, which also stops an older API from starting. Off removes the key, so the profile is again one an older API can read.
- **The kept value and the fit check are read inside the save's write transaction**, so a concurrent save can't slip in between.
- **One fit rule for the save, admission and the command:** at most half the memory limit, as T settled.
- **A profile edited by SQL so the cap no longer fits waits with `invalid_profile`.** Otherwise sealing its command would fail the whole scheduling slice (T's note 4).
- **The HTTP refusal is `invalid_request` with the field `inMemoryTmp`.** The API drops the core's text, and the setting may be a stored one the request leaves out, so a bare "Invalid fleet request" would not say why.
- **Scope cap considered, no split proposed.** The change touches more than six files, but it is one setting passed through its layers. T's tests cover it as a whole, and a part of it would not work alone.

## Reuse / extend-vs-new

Everything extends what was there: `exclusiveLabels` for "left out keeps it", `any_image` for a capability left out when
false, `ObservedSample::for_protocol` and version 2 (9290306) for the version gate, `create_args` for the argument. No new
module, table or endpoint.

## Architecture notes for A

- Wire contract: protocol version 3, one optional capability field, one optional command field.
- API contract: one optional request field, one new response field.
- The API's start raises the stored protocol maximum to 3 and never lowers it, as with version 2.
- No new dependency, and no change of dependency direction.

## Deviations from spec / wireframe

None from the brief or T's contract. The refusal's field name over HTTP is an addition.

## Tier 1 self-check (incl. tests now GREEN)

`CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`, the run's build environment:

```
cargo test -p gridops-core -p gridops-host-agent -p gridops-api --locked --no-fail-fast   -> exit 0, no failures
  gridops-core lib                 455 passed, 1 ignored
  gridops-core fleet_in_memory_tmp   2 passed
  gridops-core fleet_agent_commands 11 passed
  gridops-core fleet_protocol_versions 6 passed
  gridops-host-agent in_memory_tmp   2 passed, 1 ignored
  gridops-api lib                  209 passed, 4 ignored
  gridops-api fleet_http           189 passed, 1 ignored
cargo test -p gridops-host-agent --test in_memory_tmp -- --ignored   -> 1 passed (real container)
cargo fmt --check                                                    -> clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   -> clean
```

After the full test run I changed one doc comment in `protocol/agent.rs`; clippy, fmt and the real-container test ran after it.

Web, in a scratch copy because the worktree has no `node_modules` (removed afterwards):

```
npm run build (vite build + tsc --noEmit)                  -> exit 0
npx vitest run                                             -> 775 passed, 1 failed
npx eslint src/features/fleet tests/fleet-admin-api.test.ts -> clean
npx redocly lint docs/openapi/gridops-v1.json              -> valid
```

The one failure is `tests/platform-registry.test.ts`, which reads `docs/handoffs/145/survey.md`. My copy left out
`docs/handoffs`, so the file was missing. I did not re-run it with that folder.

The real-container test used the interactive rootless daemon, not a runner daemon. Its container was gone afterwards.

## Evidence appendix

`docs/handoffs/0394-runner-tmpfs/evidence.md`

## Tests that look wrong (for T)

None. Two behaviors have no test:

- A profile edited so the cap no longer fits waits with `invalid_profile`, and the slice carries on.
- The HTTP refusal names the field `inMemoryTmp`.

## Known issues

- **Rolling back with the option on** needs it turned off first, and those runners finished. Documented in `docs/fleet-agent.md` and the changelog.
- **An OOM kill is still possible** when a job's processes and `/tmp` together exceed the limit. The proof is for a job that only fills `/tmp`.
- **Files an image ships in `/tmp` are hidden.** No runner image was inspected. Documented.
- **The built-in host's runners don't get it**, since the host agent doesn't create them. Documented.
- **Not run:** `scripts/agent-compat-gate.sh`, which runs this agent against an older API's real binary. The version 2 session test covers the same rule in this build. It is the documented gate before an agent rollout.
- **Not done here, as the brief says:** the trial, and the before/after measurements in the issue.

## Files changed

- `CHANGELOG.md`
- `crates/gridops-api/src/fleet/profiles.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-core/src/fleet/capabilities.rs`
- `crates/gridops-core/src/fleet/protocol/agent.rs`
- `crates/gridops-core/src/fleet/protocol/inventory.rs`
- `crates/gridops-core/src/fleet/targets.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/supervisor.rs`
- `docs/fleet-agent.md`
- `docs/fleet-api.md`
- `docs/openapi/gridops-v1.json`
- `src/features/fleet/admin-contracts.ts`
