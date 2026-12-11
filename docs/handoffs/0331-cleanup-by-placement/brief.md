# [#331](https://github.com/Performant-Labs/gridops/issues/331) Clean an uncertain placement whose start was never confirmed, by placement

- Title (Conventional Commit): fix(fleet): clean an uncertain placement whose start was never confirmed by placement, resolved from the agent journal
- Closes (PR body): #331
- Rigor: in-session

The issue body follows; it is the spec. It builds on #316 (merged in #328): read `docs/fleet-automation.md` and the #328 PR body for the release-caller and reader tables that this change must keep true.

Operator rulings (fixed; do not reopen):
- The new cleanup form is sent only to an agent whose handshake says it supports it. An older agent never receives it and keeps today's behaviour.
- `Cleaned { local_absence }` is answered only after the runtime object is gone, or proven never to have existed. Nothing is released without that answer, through the existing `apply_to_placement` → `release` path.
- "No environment journaled for the placement" counts as absence.
- The lookup by environment is run again each time; a journaled `unknown` from an earlier recovery is never trusted.
- Never write a token or key anywhere, and never put one in a file a job container can read.

## Problem

After #316 (#328), an `uncertain` placement is settled only by the agent's `Cleaned { local_absence }` answer to a delivered cleanup, and its host takes no new work meanwhile. A cleanup can only be addressed to a placement whose start the agent confirmed: `expected_resource` is the runtime's object id (`LocalResourceIdentity`), which the server learns only from `RunnerStarted`, and the agent matches it exactly against its journal (`dispatch.rs`). So an uncertain placement whose start was never confirmed waits for an administrator's repair, and its host stays idle until then.

The agent can resolve it itself:
- its journal binds (placement, generation) to the prepared environment, and the runtime object is named from the environment id (`gridops-<environment>` for docker);
- `recover` / `interrupted_start` already rebuild a missing identity that way for a start cut short by a restart.

A server-only replay of the start can't be used: the journal refuses a re-sealed envelope (the request hash changes), and `validate_binding` requires the current session.

## Design

1. **A cleanup addressed by placement.** A cleanup with no `expected_resource` (or a new command kind) asks the agent to clean whatever its journal binds to the placement.
2. **Agent resolution:**
   - **Identity bound in the journal:** clean it, exactly as today.
   - **Environment journaled but no identity:** look the runtime object up by the environment's name (the `interrupted_start` lookup). If it exists, bind its identity, then clean it. If not, nothing of the placement exists.
   - **No environment journaled for the placement:** absence. The prepare journals its environment before anything runs, the rule `remains` already relies on ("a prepare never starts anything").
   - **Re-run the lookup** rather than trust a journaled `unknown` from an earlier recovery: that result is sticky, and the runtime may answer now.
3. **Answer `Cleaned { local_absence }` only after the runtime object is gone**, or proven never to have existed. An unknown or failed lookup answers unknown or failed, and nothing is released. The no-release-without-proof rule of #316 holds unchanged; settlement stays the existing `apply_to_placement` → `release` path.
4. **Gated on the agent's handshake.** The server sends the new form only to an agent whose handshake says it supports it. The protocol types are `deny_unknown_fields`, so an older agent must never receive it, and keeps today's behaviour: visible in `uncertain:<host>`, then the administrator's repair.
5. **Server:** the reconciler's `finish` issues the placement-addressed cleanup for an uncertain placement with no `RunnerStarted` evidence, on a supporting agent's host, through `issue_command` (a "may resolve" kind under #316's gate).
6. Docker, native and tart all have an answer: each either implements the lookup by environment, or answers unsupported (and the placement stays visible).

## Acceptance criteria

Each test must fail without the change.
1. An uncertain placement with no confirmed start, whose container still exists on a supporting agent: the placement-addressed cleanup is delivered, the container is removed, the answer is `Cleaned`, and the placement is settled and its host takes new work again.
2. The same, with the container already gone: `Cleaned`, settled.
3. No environment journaled for the placement: `Cleaned` (absence), settled.
4. A journaled `unknown` from an earlier recovery: the lookup runs again and its current answer is used.
5. The lookup fails or the runtime doesn't answer: no `Cleaned`, nothing released, the placement stays uncertain and visible.
6. An agent without the handshake capability never receives the new form, and its heartbeat keeps working.
7. Docs: the fleet docs say how an unconfirmed start is resolved, and what an older agent needs.
8. Checks: `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`, and the workspace tests pass.

## Out of scope

- Any release without the agent's proof.
- Changing how a confirmed start is cleaned.

