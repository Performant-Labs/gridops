# [Pool setting for the size of the in-memory /tmp](https://github.com/Performant-Labs/gridops/issues/502)

Title (Conventional Commit): feat(fleet): pool setting for the size of the in-memory /tmp (#502)

## Problem

The "in-memory /tmp" pool setting (#394) is on or off, and the size is fixed in code: `IN_MEMORY_TMP_MIB = 1024`
(`crates/gridops-core/src/fleet/protocol/agent.rs`). A job that needs more fails with `no space left on device`.

Seen 2026-12-29: parlo's Docker image check exports its 1.1 GB image to `/tmp` and unpacks it beside the tar. It failed
on both pools pinned to Io (`linux-io`, `linux-io-queue`), while the same job passes on pools that keep `/tmp` on disk.
The only workaround without a code change is to switch the protection off, which puts the writes back on Io's worn SSD.

## Wanted

The size is a per-pool setting, changeable through the API and the settings screen with no code change or release.

## Acceptance criteria

1. A pool's fleet settings carry the in-memory `/tmp` size in MiB, stored with the pool (new migration).
2. Existing pools keep today's behaviour: on/off unchanged, size 1024 MiB when none is set.
3. `PUT /api/v1/fleet/pools/{pool_id}/profile` accepts the size; left out, the pool keeps its size. `GET` returns it.
4. A save is refused when the size is zero or more than half of the pool's memory limit (the existing
   `in_memory_tmp_fits` rule), with an error that names the field.
5. A runner placed after the save gets that size in `in_memory_tmp_mib`. Host agents need no update.
6. Every place that today assumes 1024 MiB (admission, placement fit) uses the pool's size.
7. The pool settings screen shows the size field next to the in-memory `/tmp` switch, and the audit event records it.
8. API docs/OpenAPI and CHANGELOG updated.

## Where to look

- crates/gridops-core/src/fleet/protocol/agent.rs: IN_MEMORY_TMP_MIB, in_memory_tmp_fits
- crates/gridops-core/src/fleet/targets.rs: FleetSettingsInput, save_pool_fleet
- crates/gridops-core/src/fleet/admission.rs: where the size is assumed and where in_memory_tmp_mib is set
- crates/gridops-api/src/fleet/profiles.rs: save_profile, record_profile_saved
- migrations/ (next number), the pool settings screen under src/, the OpenAPI document, CHANGELOG.md

## Out of scope

- Any change to the host agent or tart agent, and any change to pool values in a running installation. No deploy.
