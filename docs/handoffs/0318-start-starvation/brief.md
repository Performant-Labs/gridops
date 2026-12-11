# [#318](https://github.com/Performant-Labs/gridops/issues/318) Start commands starve behind slow prepares

- Title (Conventional Commit): fix(fleet): deliver start commands before slow prepares, cap in-flight prepares and skip needless image pulls
- Closes (PR body): #318
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

On a host where preparing a runner is slow (the lossy host: 9–56 s per prepare), `start_runner` commands expire before they are ever delivered. The host starts almost nothing, and each retry makes it worse.

From a read-only diagnosis on 2026-12-10, against a copy of the production database at decc23d with the lossy host's agent at 4b0dd31:
- The lossy host shows 39 `start_deadline_expired`.
- Starts are cancelled undelivered (`attempt_count=0`). Even in one burst that morning, 7 of 9 starts were lost.
- Mitigation: linux-host-i has been capped at max/desired 2 since 1:06 PM MST.

**The mechanism:**
1. **One command per poll, oldest first:**
   - `gridops-core/src/fleet/registry/commands.rs` `NEXT_DELIVERY` orders by `c.cursor LIMIT 1`.
   - The agent long-polls with `limit: 1` (`gridops-host-agent/src/client.rs:166`).
   - The agent runs each command to completion before it polls again (`supervisor.rs`, around lines 432–497).
2. **Prepares are slow:** every prepare runs an unconditional `docker pull` of the runner image from Harbor (`gridops-host-agent/src/docker.rs`, around line 142, "Pull every time"). Over the lossy host's link that takes 9–56 s.
3. **Starts are short-lived and late:**
   - `start_runner` has a 30 s deadline (`START_COMMAND_DEADLINE_MILLIS`, `gridops-reconciler/src/fleet.rs:56`), minus the 5 s delivery margin (`DELIVERY_MARGIN_MILLIS`).
   - It is issued only on the next reconciler pass (~30 s) after the prepare's result: `tick` → `register_and_start` → `start_with_material`.
   - The 30 s cap is deliberate: a longer deadline can outlast the host's work authority (90 s, renewed every 15 s) and leave the placement uncertain (see #316). So lengthening it is not the fix.
4. **The result:** a start sits behind older prepares on the host's queue and is cancelled undelivered. Its retry admits another prepare, which queues ahead of the next start, so the queue never clears.

## Design

Each test below must fail without the change.
1. **Earliest deadline first:** `NEXT_DELIVERY` orders by `c.deadline_at, c.cursor`, so a short-deadline start is always delivered before a long-deadline prepare that is already queued. A command already running on the agent is not preempted.
2. **Start as soon as possible:** issue the start when the prepare's result arrives (in the result handler, or by waking the reconciler for that placement), not on the next ~30 s pass. Keep `START_COMMAND_DEADLINE_MILLIS` within the authority bound.
3. **Cap in-flight prepares per host:** admission does not let a host hold more than N prepares that have not yet started. N is configurable per host or profile, with a default that keeps a start within its window behind the prepares ahead of it. Then retries can't outrun the start window.
4. **No pull when not needed:** prepare skips `docker pull` when the local image's digest matches the registry's (a manifest HEAD or digest check, cheap compared with a pull), or when the image reference is pinned by digest and present locally. Otherwise pull with a time limit, falling back to the local copy as today. Moved tags (`latest`, rebuilt CI images) are still picked up when their digest changes.
5. **Sweep the class:** list every command kind and its deadline (prepare, start, stop, inspect, cleanup, any other) and decide whether each short-deadline kind can starve behind long ones the same way. Each one that can is covered by item 1 plus a test; each one that can't gets its reason in the PR.
6. **Visible:** count and log `start_deadline_expired` (and any other expired-undelivered command) per host with the command kind, and show it in fleet health, so starvation shows up before it stalls CI.

## Acceptance criteria

1. **Delivery order:** a host with two older pending prepares (deadline 20 min) and a newer start (deadline 30 s). The next delivery is the start (test on `NEXT_DELIVERY` and through the poll API).
2. **Start latency:** a prepare result leads to the start being issued without waiting for the next pass (assert on the time, or on no reconciler tick in between).
3. **Prepare cap:** with the cap at N, admitting N+1 placements to one host leaves the extra one queued until a prepare finishes, and it is not lost.
4. **Pull skipping:**
   - the prepare runs no `docker pull` when the local digest matches;
   - it pulls when the digest differs;
   - with the registry unreachable, the local copy serves within the time limit.
   (host-agent tests with the docker stand-in)
5. **The lossy-host scenario, end to end:** several placements on one host with prepares that each take longer than the start deadline. Every start is delivered and none expires undelivered (fails on decc23d/4b0dd31).
6. **The sweep:** the PR lists every command kind, its deadline and the verdict; each starvable kind has a test.
7. **Docs:** the fleet docs describe the delivery order, the prepare cap and when the image is pulled.
8. **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`, the workspace tests, `npm run lint` and `npm test` pass.

## Out of scope

- Lengthening the start deadline beyond the authority bound.
- Agent-side concurrency (running several commands at once).

## Notes for the implementor

- Start from master after #316 (uncertain-placement authority deadlock) has merged; #316 touches `reconciler/src/fleet.rs`, `fleet/admission.rs` and `fleet/placement.rs` too. Keep its behaviour.
- Delivery query: `crates/gridops-core/src/fleet/registry/commands.rs` (`NEXT_DELIVERY`, `DELIVERY_MARGIN_MILLIS`). Agent poll: `crates/gridops-host-agent/src/client.rs:166`; supervisor loop: `supervisor.rs`. Start issuance: `crates/gridops-reconciler/src/fleet.rs` (`tick`, `register_and_start`, `start_with_material`, `START_COMMAND_DEADLINE_MILLIS`). Prepare pull: `crates/gridops-host-agent/src/docker.rs` around line 142.
- Host-agent changes ship to every host (the lossy host first, via the operator); server changes deploy in production.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on. CI runs clippy 1.98.1 with `-A clippy::unused_async_trait_impl`.
