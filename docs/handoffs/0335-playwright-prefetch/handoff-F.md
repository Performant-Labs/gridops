# Handoff-F: Phase 6 - Prefetch new Playwright browser revisions into the browser cache

**Date:** 2026-12-11
**Branch:** feat/335-playwright-prefetch
**Issue:** #335

## What was done
- `crates/gridops-host-agent/src/playwright_cache/prefetch.rs` (new): the no-Docker side of the prefetch.
  - `prefetch_enabled` parses the setting.
  - `Prefetch` is `Clone`, and clones share the decision state through `Arc<Mutex<State>>`: the running flag, the time the next check is due, the 1 h `not_before` back-off, and the set of sighted revisions. It has `new`, `with_registry` and `with_warm_interval` (both documented "For tests").
  - `Prefetch::begin()` is one round's decision. It scans `runners/*/` for sightings and never waits.
  - `Check` is a single-flight guard. Its `Drop` clears the running flag. It has `image`, `kinds`, `leftovers`, `new_folder`, `lacking`, `latest_version` (the registry read) and `finish`.
  - `Version` is a validated newtype.
  - `prefetch_args` builds both runs' arguments, from the mount through the program's argv.
  - `pinned_folders` parses the dry run's output.
  - `PlaywrightCache::prefetch_root`, `store_names` and `runner_revisions` are added.
  - `SIGHTING_INTERVAL` is 30 s.
- `crates/gridops-host-agent/src/playwright_cache.rs`: adds `mod prefetch` and its re-exports (`Prefetch`, `prefetch_enabled` and `SIGHTING_INTERVAL` public; `Check`, `Version`, `prefetch_args` and `pinned_folders` crate-only). The module doc is updated: jobs or the prefetch install the builds, the layout gains `prefetch/`, and there are now "five" folders. The `TARGET` doc is updated.
- `crates/gridops-host-agent/src/docker.rs`: the Docker side, beside `check_playwright_cache`.
  - `pub async fn prefetch_playwright_browsers(&Prefetch)` runs one round, through `prefetch_check` and `prefetch_into`.
  - `prefetch_container` is the hardened sibling of `throwaway_run`. `prefetch_user` picks the container's user.
  - There are named limits for the dry run (5 min) and the install (1 h).
  - `npm_verify_container`'s hashing moved into a shared `cache_container(prefix, root)`. The npm name is unchanged.
  - `use anyhow::Context as _` is added.
- `crates/gridops-host-agent/src/main.rs`:
  - The module doc gains the setting.
  - `start_playwright_prefetch` warns when the setting is on but the cache is off (the helper-socket case included). Otherwise it spawns the loop.
  - `prefetch_playwright_browsers` is the loop: an interval at `SIGHTING_INTERVAL`, with the first tick immediate for the start-time check.
- `docs/fleet-agent.md`:
  - a Settings row;
  - a new "Prefetch of new Playwright releases" subsection: the setting, when it runs, what each check downloads, the kinds, the image rule, the container, failures and back-off, and the logs;
  - the sweep: the first-job note, Layout (`prefetch/`), Integrity and trust ("come from a job" or the prefetch), and Disk use.
- `docs/handoffs/0335-playwright-prefetch/evidence.md` (new): the evidence appendix.

## Design decisions
- **The order inside a check** is: remove leftover `prefetch/` children, then the image, then the kinds, then the registry read, then a fresh folder, the dry run, the lacking check, the install, `make_readable`, `harvest`, a post-harvest check, and finally `remove_runner_folder` on every path.
  - Leftovers are removed before the image check. `remove_runner_folder` tries a plain removal first, so they go even with no image.
  - The image and kinds checks come before the registry, so a check that cannot run spends no request.
- **An empty `<kinds>` is a success**, logged at info. The next check is then the daily one. It is not a failure because nothing went wrong.
- **What a failure schedules:** no check of any kind for `BACK_OFF` (1 h), and the next check is then due. So a failure is retried an hour later, and a sighting inside that hour waits.
  - I read "retried no sooner than an hour later, and the next daily check" together with A's finding 5 ("backs off until a GitHub runner has run"). Read that way, the start-time skip for want of an image is retried an hour later, not a day later.
  - The alternative was to keep the daily due time and retry only on a sighting after the hour. That would make every agent restart skip the prefetch for a day. Rejected.
- **Sightings during a running check or a back-off are consumed.** The tests leave this open, and so does T's handoff.
  - The running check already covers the latest version.
  - After a back-off, the next check is due when the hour ends.
  - A name leaves the sighted set once the store has it, so the set stays bounded. If the entry is evicted later and a job downloads it again, it triggers again.
- **Container user: the agent's own uid:gid,** taken from the metadata of the check's freshly made folder, with no libc dependency. If the agent runs as root, the user is `65534:65534` (nobody).
  - Files the install writes are therefore the agent's own, and `remove_runner_folder` removes them directly.
  - The user is not in the image's passwd, so `-e HOME=/tmp` and `--workdir /tmp` give `npx` a writable npm cache. This is the container's own `/tmp`, never a host path.
  - Alternatives were a fixed `1001` or `runner`. Both depend on the image, and both leave files the agent cannot delete.
- **Hardening beyond the ruling:** `--security-opt no-new-privileges`. The network is left at Docker's default: no `--network`, which is neither `none` nor `host`, and not the runner network `GRIDOPS_AGENT_DOCKER_NETWORK` (the prefetch has no `DockerRuntime`). The memory limit is `2g`.
- **The dry-run parser is stricter than A's "last path component".** A location counts only when it is exactly `/gridops-playwright/<name>` and `<name>` passes `browser_name`. Playwright writes the `PLAYWRIGHT_BROWSERS_PATH` it is given, so this also rejects any other parent. An output that names nothing is an error that includes a 400-character excerpt.
- **Post-harvest check:** after the harvest, each folder that was lacking must now be in the store. Otherwise the check fails, with a warning and a back-off. This catches a harvest that refused an install, and still counts a concurrent Cleanup that stored the same revision as a success.
- **Registry client:**
  - The client is built per read, so a build error becomes a warning and a back-off.
  - Plain HTTP is allowed only on loopback, with `client.rs`'s host list.
  - The User-Agent is `GridOps host agent/<version>`, with a connect timeout of 10 s and a total timeout of 30 s.
  - No redirects are followed.
  - The body is bounded at 1 MiB, checked by `Content-Length` first and then while chunks are read.
- **Version check:** at most 64 bytes, a digit first, then only ASCII letters, digits, `.`, `-` and `+`. `native.rs`'s rule, plus a leading digit (so it is never an option) and `+` (build metadata).

## Reuse / extend-vs-new
This extends `PlaywrightCache`, as the brief and A's rulings 2-3 call for.
- `harvest` is called unchanged, after `make_readable`. The folder is made with `tree::shared_folder` and removed with `remove_runner_folder`. `remove_container` is reused.
- Nothing outside `harvest` stages, places, renames into `store/` or writes a manifest.
- The new `prefetch.rs` submodule is the placement the brief allows ("a `playwright_cache/prefetch.rs` submodule is fine"), following `package_cache.rs` and `package_cache/cargo.rs`.
- `cache_container` is a spec'd refactor-to-extend of `npm_verify_container`, so the fixed-name rule ("follow `verify_npm_cache`: a fixed name per cache root") is not duplicated. The npm container's name is byte-for-byte the same.

## Architecture notes for A
- **Layers:** no-Docker (`playwright_cache::prefetch`) and Docker (`docker.rs`). `playwright_cache` does not import `crate::docker`. Its doc links to `crate::docker::prefetch_playwright_browsers`, which is a rustdoc link only. `docker.rs` imports `playwright_cache::{self as playwright, PlaywrightCache, Prefetch}`.
- **New public interface:** `playwright_cache::{Prefetch, prefetch_enabled, SIGHTING_INTERVAL}` and `docker::prefetch_playwright_browsers`. The crate-only items are `Check`, `Version`, `prefetch_args`, `pinned_folders` and `PlaywrightCache::prefetch_root`.
- **No new dependency.** `reqwest`, `url`, `uuid` and `sha2` were already dependencies.
- **Unchanged:** `DockerRuntime` (no field), Prepare, Start, Cleanup, `runner_args`, `throwaway_run`, `harvest`, `make_readable` and `remove_runner_folder`. The hourly pass does not touch `prefetch/`, and the next check removes a leftover.
- **Shared code changed:** only `npm_verify_container`, which now calls `cache_container` (same output).

## Deviations from spec / wireframe
None in behaviour. Two choices are documented where the spec leaves room: failure means a retry an hour later, and sightings during a running check or a back-off are consumed.

## Tier 1 self-check (incl. tests now GREEN)
Every command ran under the run's build env and process guard.
```
$ cargo test -p gridops-host-agent --test playwright_prefetch
running 12 tests
test only_the_value_on_turns_the_prefetch_on ... ok
test a_version_whose_browsers_the_store_has_installs_nothing ... ok
test a_dry_run_that_fails_or_names_no_folder_installs_nothing_and_backs_off ... ok
test the_prefetch_container_is_hardened_and_sees_only_its_own_folder ... ok
test a_newer_version_is_prefetched_and_the_next_prepare_copies_it ... ok
test a_new_revision_in_runner_folders_triggers_one_check ... ok
test a_failed_registry_read_is_logged_and_backs_off ... ok
test a_sighting_during_a_prefetch_does_not_start_a_second ... ok
test a_failed_install_stores_nothing_and_backs_off ... ok
test with_no_runner_image_yet_the_check_starts_no_container_and_backs_off ... ok
test an_unsafe_or_oversized_registry_answer_starts_no_container ... ok
test the_kinds_asked_for_are_the_ones_the_store_holds ... ok
test result: ok. 12 passed; 0 failed   (then 3 more runs in a row: 12 passed each, ~4.0 s)

$ cargo test -p gridops-host-agent        (whole crate)
lib 38 ok; dispatch 1+13 ok; docker_gitlab 11; docker_pull 4; docker_runtime 1+1+4; git_cache 44;
package_cache 17; playwright_cache 11; playwright_prefetch 12; runner_cache 17; version 1 -- all ok, 0 failed

$ cargo fmt --all -- --check                                                         exit=0
$ cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   (CI's gate)
    Finished `dev` profile ... clippy exit=0
```
Without CI's `-A`, `clippy --all-targets` warns only in files this change does not touch (`native.rs:206`, `helper.rs:208`, `tests/dispatch.rs`). These are the warnings T noted.

## Evidence appendix
`docs/handoffs/0335-playwright-prefetch/evidence.md`. It covers:
- the image setter;
- the direct-first removal;
- `rm -f` of a missing container counting as success;
- `docker_within`'s client-only kill and stderr in its error;
- the harvest refusing unreadable files;
- the size limit measuring only `store/`;
- `shared_folder`'s mode 0777.

## Tests that look wrong (for T)
None.

## Known issues
- These are not covered by tests, as T's RED handoff already says: the two time limits, `rm -f` after a timeout, and plain HTTP being refused for a non-loopback registry. The code is `prefetch_container` (`docker.rs`) and `Check::latest_version` (`prefetch.rs`).
- **Runtime matters not verifiable headlessly:**
  - The remembered image needs `npx` on PATH. pl-runner has it; other GitHub runner images may not, which shows up as a failed dry run (warning, back-off).
  - The real Playwright 1.63+ `--dry-run` output is assumed to match the format T captured (`Install location:    <path>`). A change shows up as a "named no browser folder" warning, never as a silent pass.
- **Cost of a failure that persists:** a failure retries hourly. With an image that lacks `npx`, that is one registry read and one dry-run container per hour. A missing image costs no network.
- **Never pinned, deliberately:**
  - The start-time skip warns on every agent start until a GitHub runner has started. The brief lists the image lookup among the failures logged as warnings.
  - The prefetch uses Docker's default bridge, not `GRIDOPS_AGENT_DOCKER_NETWORK`. This is documented.

## Files changed
- `crates/gridops-host-agent/src/playwright_cache/prefetch.rs` (new)
- `crates/gridops-host-agent/src/playwright_cache.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
- `docs/handoffs/0335-playwright-prefetch/evidence.md` (new; handoff artefact)
