# Handoff-R: Phase 8 - In-memory /tmp for a pool's runners (#394)  (combined review)

**Date:** 2026-12-22
**Branch:** issue-394-runner-tmpfs
**Issue:** #394
**Diff base:** 872975e3668911fe442d4bf52941f63bb9e7f6f6   **Diff head:** c4c824d550dd4a6115b6297d56268b56499a69c0
**Reuse map:** docs/handoffs/0394-runner-tmpfs/brief.md (section "Work"; the brief has no separate Reuse map table)
**Handoff-T reviewed:** docs/handoffs/0394-runner-tmpfs/handoff-T-green.md
**Handoff-F reviewed:** docs/handoffs/0394-runner-tmpfs/handoff-F.md
**Verdict:** PASS

## Summary

PASS. F extended the objects the brief named and built no parallel path: the argument is added inside `create_args`, the
setting is one optional field on `ExecutionConfiguration`, the mixed-fleet rule follows the version approach of 9290306,
and no table, module, endpoint or migration is new. The work matches the brief and the "Scope for this change" comment.
Two non-blocking findings.

## T precondition

Confirmed: T-green reports PASS with no blocking issue. I did not re-run the tests; the results cited here are T's.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `docs/fleet-agent.md:404` | The runner's diagnostics log is in `/tmp`, so with the option on it is gone as soon as the container stops; on disk it can still be copied out of a stopped container until cleanup removes it. The page says only that `/tmp` is empty again on restart. It also calls these files small, which was not measured for a long-lived persistent runner, whose log now counts toward the runner's memory. | Follow-up: say in the page that the log is lost when the runner stops, and limit "small" to what is known. |
| 2 | spec | warn | `src/features/fleet/fleet-ui.tsx:78` | The web form sends no `inMemoryTmp`, so lowering the memory of a pool that has it on below 2048 MiB is refused with the generic message. The API names the field in `details.field`, which the form does not show. | Follow-up: have the pool's fleet form say that the in-memory `/tmp` is in the way. |

No drift and no duplication finding.

## Anti-duplication and drift

| Object | What F did | Judgment |
|---|---|---|
| `create_args` (`docker.rs`) | One conditional `--tmpfs` inside it; both runner kinds (GitHub and GitLab) go through it | extended |
| `ExecutionConfiguration` (`protocol/agent.rs`) | One optional field, left out when unset; the fit check sits in the existing shape check | extended |
| Protocol versioning (9290306) | Version 3 and `ObservedBackend::for_protocol`, the same shape as `ObservedSample::for_protocol`; applied to both inventory build sites | extended |
| `CapabilityReport` | One flag, left out when false, as `any_image` is | extended |
| `save_pool_fleet` / `pool_fleet` | "Left out keeps it", as pins and `exclusiveLabels` do; read inside the save's write transaction | extended |
| `OperatorConfiguration` / `config_json` | The setting is stored in the existing JSON column; off removes the key | extended; avoids a migration |
| `invalid_field` (`profiles.rs`) | Reused to name the field | extended |
| `profileSchema` (web client) | One defaulted field, as `hostIds` and `exclusiveLabels` | extended |

`in_memory_tmp_fits` is the single fit rule used by the save, admission and the command check. Dependency direction and
layering are unchanged. The new host-agent test file carries its own stand-in `docker`, as the neighboring test files do.

## Spec compliance

| Requirement | Checked | Compliant |
|---|---|---|
| Per pool, off by default | `FleetSettingsInput.in_memory_tmp`, save and read paths, core tests | YES |
| Cap 1 GB | `IN_MEMORY_TMP_MIB = 1024`, constant | YES |
| Option off: arguments identical | `create_args` adds nothing without the field; `config_json` is left as before; command bytes unchanged (`skip_serializing_if`) | YES |
| Option on: `rw,nosuid,nodev,exec,mode=1777,size=<cap>` | `docker.rs` | YES |
| Cap that does not fit is refused or reported | Refused at save and in the command check; a stored profile that no longer fits waits with `invalid_profile` | YES (the "half of the memory limit" threshold is T's choice; a 4 GB pool passes) |
| Older agent: option not applied | Sent only to a backend that declared it; the upsert replaces stored capabilities on every inventory, so an upgraded or downgraded agent is reflected | YES |
| Older control plane | Capability stripped below protocol 3; T ran the compat gate against the base commit | YES |
| Full `/tmp` gives ENOSPC, not an OOM kill | Real-container test, read here and run by T | YES, for a job that only fills `/tmp` |
| What else uses `/tmp` at start | Start scripts write there after start; secret comes on stdin; `docker cp` reads `_diag` under the working directory, not `/tmp`; shared work and runner roots are under `/var/lib/gridops-agent` | YES (files shipped by an image are not inspected; documented) |
| No migration | No file under `migrations/` in the diff | YES |
| PR body: trial and how to turn it off | The PR does not exist yet | Not checkable; for the PR step |

Spec sanity check: no defect found in the brief.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | optional in, always out; older server reads as off in the web client |
| Error handling | PASS | refusal at save, command check and admission; finding 2 is the UI wording |
| UI/UX match to spec | N/A | no form control asked for |
| Accessibility | N/A | no visual change |
| Architecture gate | PASS | no `block` drift or duplication finding (table above) |
| Code organization | PASS | no dead code or TODOs |
| Security | PASS | a boolean from an admin; the size is a server constant; `nosuid,nodev` set |
| Performance | PASS | one extra capability parse per admitted runner, one extra query per profile read |
| Visual regression | N/A | `uiSurface: false` |
| Naming consistency | PASS | `inMemoryTmp` / `in_memory_tmp` / `in_memory_tmp_mib` follow the neighboring forms |
| Test quality (`testing/test-quality.md` section 7) | PASS | each new test names one behavior at the cheapest tier that shows it; the API, core and host-agent tests cover different seams; nothing to delete or merge |

## Visual diff results (visual / web projects only)

N/A. The brief says `uiSurface: false`; the only web change is a response schema field.

## Scope check

The scope matches the brief: no trial, no pool change, no work folder or job-container change, no web control. The HTTP
`details.field` on the refusal and the audit entry's `inMemoryTmp` are small additions that serve "clearly report".

## Advisory notes

- Rollback of the API: every upgraded Docker agent stores the capability whether or not a pool uses the option, so an
  older API would likely hold a machine's work as `capability_unverified` until that agent reconnects and reports on the
  older protocol. This is from reading code (T-green notes the same); it was not run.
- `execution_configuration_has_exactly_its_four_fields` (`crates/gridops-core/tests/fleet_agent_commands.rs`) still
  passes because the fifth field is left out when unset, but its name no longer describes the struct.
- For the PR body: the trial, how to turn the option off, and that the real-container test is ignored in CI and ran on a
  separate throwaway daemon. The body uses `Refs #394`, not `Closes`.
