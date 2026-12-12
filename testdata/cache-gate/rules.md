# Cache-gate rules (shared by the playbook checker and the GridOps daily scan)

This folder is the one rule set. The playbook copy (`workflow/cache-gate/`) is canonical. GridOps keeps a byte-identical vendored copy, and both repositories run every fixture here and must produce exactly `expected.json`. `FIXTURES.sha256` pins the set: change the rules or fixtures in playbook first, then re-vendor.

## Why
On a GridOps runner with the host package cache (`GRIDOPS_HOST_CACHE=on`), installs are served from the host's shared cache, and a GitHub Actions cache save or restore only costs uplink time: 13–26 minutes per save on a high-loss link. A cache step must therefore be off there.

## Terms
- **Scanned files:** `.github/workflows/*.yml` and `*.yaml` (each job under `jobs:`), and `.github/actions/**/action.yml` / `action.yaml` with `runs.using: composite` (its `runs.steps`, reported as job `(composite)`). Files are parsed as YAML, never matched with regexes over raw text. A job that calls a reusable workflow (`jobs.<id>.uses`) has no steps and is skipped.
- **Detect step:** a step whose `run` writes `GRIDOPS_HOST_CACHE=` to `$GITHUB_ENV`.
- **Gate:** the expression `env.GRIDOPS_HOST_CACHE != 'on'`. Whitespace and the quote character (`'` or `"`) don't matter, and it may sit inside a larger `${{ }}` expression.
- **Step index:** 0-based, within the job's `steps` list.
- **Action match:** `uses: <owner>/<repo>@<ref>`, with surrounding quotes and a trailing comment ignored. The major version comes from a `vN` / `vN.x.y` ref. Any other ref (a SHA, a branch) has an **unknown** version, which counts as the newest behaviour.

## Rules
| Id | Fires on | Message (the fix) |
|---|---|---|
| CG1 | **An ungated cache.** (a) `actions/setup-node`, `actions/setup-python`, `actions/setup-java` or `actions/setup-go` with a `cache` input that is non-empty, not `false` and doesn't contain the gate. (b) `actions/setup-go` v4+ (or unknown) with **no** `cache` input, since it caches by default. (c) `actions/cache`, `actions/cache/restore` or `actions/cache/save` whose step `if` doesn't contain the gate. | `CG1 <file> job <job> step <n>: a GitHub Actions cache that is not off on GridOps hosts with the host package cache. Add the detect step before it and gate the cache: cache: ${{ env.GRIDOPS_HOST_CACHE != 'on' && '<cache>' || '' }} (for actions/cache: if: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}).` |
| CG2 | **setup-node's package-manager cache left on.** `actions/setup-node` v5+ (or unknown) with no `package-manager-cache` input, which defaults it on. Or any setup-node whose `package-manager-cache` is neither `false` nor gated. | `CG2 <file> job <job> step <n>: setup-node turns its package-manager cache on (v5+ does when package-manager-cache is left out). Set package-manager-cache: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}, or false.` |
| CG3 | **A gate with no detect step before it.** A step containing the gate (in any input or its `if`) with no detect step earlier in the **same** job. The variable only exists for steps after the one that writes it. **Not applied to composite actions:** their steps inherit the calling job's environment, so the detect step belongs in the calling workflow, before the step that uses the action (see `good-composite-gated-no-detect`). | `CG3 <file> job <job> step <n>: reads env.GRIDOPS_HOST_CACHE before any detect step in this job wrote it, so the gate is always open. Add the detect step earlier in the same job: run: echo "GRIDOPS_HOST_CACHE=${GRIDOPS_HOST_CACHE:-off}" >> "$GITHUB_ENV".` |

One step can fire more than one rule (see `bad-yaml-extension`). Findings are reported sorted by file, job (in document order), step, then rule.

## Fixtures
`fixtures/<case>/` is a repository tree. `expected.json` maps each case to its exact findings, as `{file, job, step, rule}`. A `good-*` case has none.
