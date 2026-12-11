# Brief: #335 fix-forward: run the skipped start-time prefetch check as soon as the runner image is known

Title (Conventional Commit): fix(host-agent): run the Playwright prefetch at the first Prepare that names the runner image

Issue: #335 (reopened; its body now carries the rule below and acceptance 7). The prefetch itself merged in #336 (3d7cca4). This change is only the start-time behaviour.

## The defect

`crates/gridops-host-agent/src/playwright_cache/prefetch.rs` and `docker.rs` (`prefetch_check`): right after an agent start no runner image is known, so `prefetch_check` returns an error ("no GitHub runner has started with the Playwright cache since the agent started…"), and `Check::finish(false)` sets the one-hour `BACK_OFF`. The image is remembered only at Start (`add_playwright_cache` → `remember_image`). So after every agent restart or swap the first real check runs only after a runner has *started* and the hour has passed. The operator's rule: the skipped first check runs as soon as the agent learns the runner image, at the first `prepare_environment` that names it, not at the next tick of a back-off or the daily check. The test `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off` (tests/playwright_prefetch.rs) currently asserts the opposite ("a check skipped for want of an image must back off like any failure") and must be rewritten.

## Required behaviour

1. **Learn the image at Prepare.** In `DockerRuntime::prepare` (docker.rs), for a GitHub target with the Playwright cache on, remember `prepare.image` in the Playwright cache (`remember_image`), after `ensure_image` succeeds (the image is then present locally; the prefetch never pulls). Start keeps remembering it too. GitLab targets: unchanged (no remember).
2. **No image is a skip, not a failure.** A check that finds no image starts no container (as today), logs one `info` line (not a warning), and does not set `BACK_OFF` / `not_before`. It leaves the check owed: the prefetch state records that the start-time check is still owed (e.g. `due` stays `None`, or an explicit "awaiting image" flag), so `begin()` keeps returning `None` cheaply while no image is known and returns a check at the first round after one is known, with a reason like "the runner image is now known". Leftover-folder removal that runs at the start of a check must not loop or spam while waiting: it may run once per owed round only if it needs no image; otherwise skip it until the image is known.
3. The round interval stays `SIGHTING_INTERVAL` (30 s), so "the next round" after a Prepare is at most 30 s later. Do not add a wake-up channel unless it is trivially small; 30 s is acceptable.
4. Everything else in #335 unchanged: real failures (registry, dry run, install, harvest) still back off an hour; a sighting during a running check still starts nothing; the setting off still means no registry read and no container.
5. `docs/fleet-agent.md`: the prefetch section says the start-time check runs at the first GitHub Prepare after the agent starts (the image is learned there), and that "no runner image yet" is an info line, not a warning.

## Tests (T writes them first; RED before F)

- Rewrite `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off` into `with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it`: a fresh agent with no image → round → no container, no image lookup or pull, no registry read; then a GitHub **Prepare** (no Start) naming the image → the very next round of the **same** `Prefetch` (no new agent, no `with_warm_interval` shortcut to fake the daily check, no time travel past `BACK_OFF`) starts the dry run in exactly that image. Assert the dry run's image is the prepared one.
- A second test: after the no-image skip, a real failure (e.g. registry read failing once the image is known) still backs off an hour, so the skip path did not weaken back-off.
- A GitLab Prepare does not make the image known (no dry run follows).
- Existing tests otherwise unchanged and green.

## Constraints

- Rust format, clippy (as CI runs it) and the full workspace tests green. The repo is public: no private host, tailnet or account names in code, docs or commit text.
- No change to the server, the protocol or any setting name.
