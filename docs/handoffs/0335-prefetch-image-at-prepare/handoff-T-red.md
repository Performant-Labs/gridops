# Handoff-T-red: Phase 4 - Run the skipped start-time Playwright prefetch at the first Prepare that names the runner image

**Date:** 2026-12-11
**Branch:** fix/335-prefetch-image-at-prepare (code base 6d47071)
**Brief / wireframe reviewed:** docs/handoffs/0335-prefetch-image-at-prepare/brief.md; wireframe N/A (agent behaviour, logs and docs only); docs/handoffs/0335-prefetch-image-at-prepare/handoff-A.md

## A precondition

Confirmed: A returned PASS on the plan (Phase 3, `handoff-A.md`, commit 6d47071). The tests follow A's rulings 1 and 2 only where the brief leaves room. Where the brief fixes the behaviour, they pin the brief.

## Tests authored

All tests are in `crates/gridops-host-agent/tests/playwright_prefetch.rs`. The integration tier is the cheapest one that works. The behaviour crosses `DockerRuntime::prepare` (docker.rs) and `Prefetch::begin()`/`prefetch_playwright_browsers` (prefetch.rs, docker.rs). They share only the cloned `PlaywrightCache`, whose `image()` is `pub(crate)`. Only the public runtime-plus-round path, run against the file's existing stand-in `docker` and registry, can observe it, and no unit seam exposes it.

The old `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off` is **removed**. It asserted the opposite rule ("a check skipped for want of an image must back off like any failure"). Its other half, that a later agent with the image known checks at once, is already pinned by every `bump`-based test.

| Test | Brief criterion / behaviour it pins |
|---|---|
| `with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it` | Req. 1, 2, 3; the brief's first test; Acceptance 7. **Setup:** a fresh agent whose cache knows no image (the store came from an earlier agent's runtime). **Two rounds of one `Prefetch`:** no `npx` container; no `pull`/`image…`/`run` docker call; no registry read. **Then:** a GitHub **Prepare** (no Start) naming `PREPARED_IMAGE`, a tag distinct from the `IMAGE` that Starts use. **Next round of the same `Prefetch`:** with no `with_warm_interval` and no new agent, its first `npx` run is a `--dry-run` in exactly `PREPARED_IMAGE`; every `npx` run is of that image; one registry read; the `prefetch check (…)` line names the image. **Logs, checked last** so the RED shows the headline failure: no `WARN` during the waiting rounds, and exactly one `INFO` `Playwright cache:` line mentioning "image" across the two waiting rounds. |
| `after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour` | Req. 4; the brief's second test. **Wait:** with the registry answering 500, a round with no image reads nothing. **GitHub Prepare, then a round:** the registry is read (the wait set no back-off), and a `Playwright cache:` warning names 500. **Then:** the registry is good again and a runner shows `chromium-1229`, a sighting that outside a back-off starts a check at once. Two rounds read nothing and start no container, so the failure still backs off an hour. |
| `a_gitlab_prepare_does_not_make_the_runner_image_known` | Req. 1 "GitLab targets: unchanged"; the brief's third test. **Wait round.** **GitLab Prepare** in `GITLAB_IMAGE`, with `requires_docker_socket: true` and the request's `docker_socket: true`; asserted `is_succeeded`, so the filter is what's tested, not the early refusal at `docker.rs:143-145`. **Next round:** no `npx` run and no registry read. **Then a GitHub Prepare:** the next round runs the dry run, so the check stayed owed through the GitLab Prepare. That tail is what makes this a valid RED. Without it the test would pass today, since the current code backs off. |

Helper changes in the same file (test support, no production code):

- **Stand-in:** it plays Playwright in the image named by a new optional `image` file (default: `IMAGE`, the old value), so a dry run in `PREPARED_IMAGE` parses.
- **New request helpers:** `prepared(target, image, docker_socket)`, `github_prepared_in(image)`, `gitlab_prepared()` and `prepare_request(env, prepared)`. `github_prepared()`/`github_prepare()` are kept, with the same output as before.
- **Other new helpers:** `after_image_in(run, image)` (`after_image` delegates to it), `docker_calls`, `uses_an_image` and `machine_with_no_image`.
- **Module doc:** "agent start" now covers the wait for an image.

The other 11 tests are unchanged and green.

## RED confirmation

Run (under the run's build env and process guard):
`cargo fmt --all -- --check` → clean.
`cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` → exit 0.
`cargo test -p gridops-host-agent --test playwright_prefetch` →

```
test result: FAILED. 11 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.87s
failures:
    a_gitlab_prepare_does_not_make_the_runner_image_known
    after_the_wait_for_an_image_a_failed_check_still_backs_off_an_hour
    with_no_runner_image_yet_the_check_waits_and_runs_at_the_first_prepare_that_names_it
```

Each fails at its feature assertion, after its setup, the waiting rounds and the Prepare (asserted `is_succeeded`) all passed:

- `with_no_runner_image_yet_…`: `Error: the first round after a GitHub Prepare names the runner image must run the owed check's dry run in that image (registry.example/pl-runner:prepared): []`. The captured log shows why. Today the waiting round logs `INFO … prefetch check (at agent start)`, then `WARN … Playwright cache: prefetch failed, so no check runs for an hour: no GitHub runner has started …`, and the hour's back-off swallows the round after the Prepare.
- `after_the_wait_…`: `Error: the first round after a GitHub Prepare names the image must run the owed check: []`. The registry is never read, because of the same back-off.
- `a_gitlab_prepare_…`: `Error: the check stays owed through a GitLab Prepare: the first round after a GitHub Prepare must run its dry run in registry.example/pl-runner:pinned: []`.

None fails on an import, compile or setup error.

**Satisfiability and mutation probe.** This ran in a throwaway copy under `/tmp`; the copy was then removed and the worktree's production code was never touched.

- **Satisfiable:** the minimal change from A's rulings makes all 14 tests pass. That change is `remember_image(&image)` in Prepare's GitHub-only Playwright block, plus an `awaiting_image` flag in `begin()` that returns `None` with one `info` line while `cache.image()` is `None`.
- **Each new test catches its own regression**, failing at its own assertion:
  - logging the wait at `warn`: test 1 fails with `waiting for the runner image is no failure, so it warns nothing: [… WARN … no runner image yet …]`;
  - dropping `not_before` from `finish(false)`: test 2 fails with `… a sighting in that hour starts no check (2 registry reads, 2 prefetch containers)`;
  - remembering the image on a GitLab Prepare: test 3 fails with `a GitLab Prepare must not make a runner image known …`.
- **A note for later phases:** the probe shared the run's target dir. Cargo keys workspace-member artifacts by package, not path, so it then reused the probe's test binary for the worktree. I ran `cargo clean -p gridops-host-agent -p gridops-core` before the RED run above, which was rebuilt from the worktree (`Compiling gridops-host-agent … Finished test profile in 23.47s`).

## Ready for F

RED is valid; F may implement against these tests. Notes for F:

- The waiting `info` line must contain `Playwright cache:` and the word `image`, and be logged **once** across rounds.
- The check line after the wait must contain `prefetch check (` and the word `image`, e.g. `(the runner image is now known)`.
- No `warn` may be logged while waiting, including from leftover removal: a removal that needs no image is fine, one that would warn for lack of an image must wait.
- The test asserts no `pull`/`image …`/`run` docker call while waiting.
- Docs (req. 5) and the comment sweep (A finding 3) are not test-pinned. S checks them.
