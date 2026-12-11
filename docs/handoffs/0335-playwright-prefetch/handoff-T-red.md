# Handoff-T-red: Phase 4 - Prefetch new Playwright browser revisions into the browser cache (#335)

**Date:** 2026-12-11
**Branch:** feat/335-playwright-prefetch (head 6406120; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0335-playwright-prefetch/brief.md` (amended at b681dae), `handoff-A.md` (round 2, with round 1's findings 2-9 as adopted rulings), `decisions.md`. Wireframe: N/A (no UI).

## A precondition
Confirmed: A returned **PASS** on the plan in round 2 (6406120), with no block findings and 5 warn findings. The tests take round 2's findings 1-4, and round 1's rulings 2-9, as the contract where they have observable behaviour. Finding 5 (docs) and round 1's finding 9 (docs sweep) have none, so S checks them.

## Contract the tests fix (F must provide these names)
In Rust, a RED over new items starts as a compile RED, as on #304, #298 and #299. The names follow A's placement rulings: the no-Docker side is in `playwright_cache`, and the Docker side is one `pub async fn` in `docker.rs`.

- `playwright_cache::prefetch_enabled(Option<&str>) -> bool` returns true only for `Some("on")`.
- `playwright_cache::Prefetch` is `Clone`, and clones share the decision state: the running flag, the 1 h back-off, the next daily check and the set of sighted revisions. A `pub use` from a `prefetch.rs` submodule is fine.
  - `Prefetch::new(PlaywrightCache)` takes the cache. Use a clone of the runtime's, so the remembered image is shared.
  - `with_registry(self, base_url: impl Into<String>) -> Self` is "For tests". The registry is read at `<base>/playwright-core/latest`. The tests serve plain HTTP on `127.0.0.1`.
  - `with_warm_interval(self, Duration) -> Self` is "For tests": the daily check's interval, default 24 h. The tests set 1 ms to tell a back-off apart from "not due yet".
- `docker::prefetch_playwright_browsers(&Prefetch)` returns `()`: failures are logged and never returned. It is **one round** of the loop `main.rs` spawns:
  - it scans `runners/*/` for sightings;
  - it decides whether a check is due: at start, by the day, or on a new sighting; never while one runs, and never during the back-off;
  - if one is due, it runs that check to its end (harvest and folder removal included) before it returns.
  - It must not wait for a check that another clone is running (see `a_sighting_during_a_prefetch_does_not_start_a_second`).

**What the stand-in Docker expects** (`STAND_IN` in the test file):
- A prefetch container is a `docker run` whose `--entrypoint` is `npx` or a path ending in `/npx`, and whose image is the remembered runner image.
- The program's arguments come after the image, exactly:
  - dry run: `--yes playwright@<version> install --dry-run <kinds…>`;
  - install: `--yes playwright@<version> install <kinds…>`.
- The browsers folder is found from `-e PLAYWRIGHT_BROWSERS_PATH=<target>` and the one `--mount` whose target is `<target>`. Its source must lie under the test's state dir. Any target path works.
- The dry run prints Playwright 1.63's real format: a title line, `  Install location:    <target>/<name>`, `  Download url: …`, then a blank line. The format was captured from `playwright-core` 1.63.0's own `install --dry-run`.
- The install writes each pinned folder as Playwright does: `bin/browser`, a relative link `bin/browser-alias`, `INSTALLATION_COMPLETE`, and `deb.deps` at **mode 000**. So the harvest refuses the install unless `make_readable` runs first, which pins A's ruling 3.
- `rm -f <any name but the runner's>` succeeds (the leftover is already gone).

## Tests authored
All 12 tests are in one new file, `crates/gridops-host-agent/tests/playwright_prefetch.rs`. It has its own stand-in `docker` (the runner part is copied from `tests/playwright_cache.rs`) and a stand-in registry (hyper, on loopback). No existing test file changes, and `Cargo.toml` does not change. Store fixtures come from a real Start, a job write and a Cleanup harvest, so no test writes a manifest.

| Test | AC / behaviour | Tier, and why |
|---|---|---|
| `only_the_value_on_turns_the_prefetch_on` | Design "opt-in", **AC5**: only `on` turns the prefetch on. | Unit test on the pure parser. `main.rs` has no tests. |
| `a_newer_version_is_prefetched_and_the_next_prepare_copies_it` | **AC1**. The store holds `chromium-1228`, `chromium_headless_shell-1228` and `ffmpeg-1011`, and the registry names 1.64.0, which pins `*-1229` and the same ffmpeg. One registry read happens, at `/playwright-core/latest` with a User-Agent. Then come the dry run and the install, as exact argv. The store ends with exactly the old set plus `chromium-1229` and `chromium_headless_shell-1229`, each with a manifest. `prefetch/` is empty afterwards. The next Prepare copies `chromium-1229` as installed (content, link kept, marker). | Integration. It crosses the registry, Docker, harvest and Prepare. |
| `the_prefetch_container_is_hardened_and_sees_only_its_own_folder` | Operator rulings and the "Container" ruling, on both runs:<br>- `--rm`, `--pull never`, `--cap-drop ALL` with no `--cap-add` or `--privileged`;<br>- one non-root `--user`, and `--memory`;<br>- network neither `none` nor `host`;<br>- no runner label, no `-v`, `--volumes-from` or `--env-file`, and no pass-through `-e`;<br>- exactly one read-write bind `--mount` of a child of `playwright-cache/prefetch/`, named by `PLAYWRIGHT_BROWSERS_PATH`, the same folder for both runs;<br>- no `docker.sock`, and no other state-dir path in any argument;<br>- one fixed `--name`, shared by both runs, with a `docker rm -f <name>` before **each** run (A round 2, finding 4). | Integration, on the `docker run` argv the stand-in records. |
| `a_version_whose_browsers_the_store_has_installs_nothing` | **AC2**. Exactly one dry-run container and no install. The store listing and the manifests' mtimes are unchanged. The check's folder is removed. So is a leftover `prefetch/` child of an earlier check, and its complete-looking `chromium-1300` is never stored (A round 2, finding 3). | Integration. |
| `the_kinds_asked_for_are_the_ones_the_store_holds` | Design (a) "of the kinds the store already holds", and A round 2, finding 2. Six stores:<br>- all five names asks for exactly {chromium, firefox, webkit};<br>- `chromium_headless_shell` alone asks for {chromium};<br>- firefox with `chromium_tip_of_tree` and ffmpeg asks for {firefox};<br>- ffmpeg alone, unmapped names with ffmpeg, and an empty store start **no container**.<br>Each kind is asked once, as its own argument, in both runs. | Integration: the kinds can only be seen in the argv. |
| `a_new_revision_in_runner_folders_triggers_one_check` | **AC3**, Design (b). The start check reads the registry once. A runner showing only store revisions does not trigger a check, and the next daily check is a day away. Two runners showing an incomplete `chromium-1229` trigger one check. A third runner showing it, plus an off-pattern `chromium-headless-shell-1240` and a `.links` file, over two rounds, triggers none. A new `chromium-1230` triggers one more. | Integration. The sightings are folders the tests make under `runners/`. |
| `a_sighting_during_a_prefetch_does_not_start_a_second` | Rules, single flight. Clone A's start check blocks in its dry run (stand-in `dry-run-block`/`release`). A runner then shows `chromium-1229`, and clone B's round runs. The release comes 500 ms later. In total there is 1 registry read and 1 container. | Integration, with file handshakes and no timing race. |
| `a_failed_registry_read_is_logged_and_backs_off` | **AC4**, registry. The control: with a 1 ms daily interval, two good rounds read twice. A 500 answer starts no container and logs a `Playwright cache:` WARN containing `500`. The next round, though the daily check is due, reads nothing (back-off). | Integration, with log capture (the `Captured` pattern from `tests/git_cache.rs`). |
| `a_failed_install_stores_nothing_and_backs_off` | **AC4**, install. The install writes a partial `chromium-1229` and a complete-looking `chromium_headless_shell-1229`, then exits 1. Nothing is stored, `prefetch/` is empty, and a WARN contains the reason (`ENOSPC`). The check backs off. The next Prepare and Start succeed and get the store as it was. | Integration. |
| `a_dry_run_that_fails_or_names_no_folder_installs_nothing_and_backs_off` | A round 2, finding 1. Two cases:<br>- a dry run whose output names no browser folder (a changed label, `<system>`, a `…/../../etc` path), which counts as a failure, not as "the store has everything";<br>- a dry run that exits 1.<br>Each case logs a WARN, starts no install, stores nothing, leaves no folder, and backs off. | Integration, with the stand-in printing the fixture output. |
| `with_no_runner_image_yet_the_check_starts_no_container_and_backs_off` | Operator ruling "If none is present, log it and skip", and A round 1, finding 5. With no remembered image, no container starts and there is no `pull`/`images` call. A Start that follows does not make the next round check (back-off). A fresh agent whose cache knows the image does start the dry run. That last step is the positive control. | Integration. |
| `an_unsafe_or_oversized_registry_answer_starts_no_container` | Rulings on version validation and a bounded body. The control: `1.63.0` starts its dry run. None of these starts a container:<br>- `1.64.0; touch /pwned`, `1.64.0 chromium`, `$(id)`, `1.64.0\nfirefox`, `--registry=http://…`, `""`;<br>- a number, no `version` field, non-JSON;<br>- a valid document padded to **32 MiB**. | Integration, through the stand-in registry. |

**Deliberately not tested** (left for S, A-dup and T-green):
- `main.rs`, a binary with no tests: the loop's spawn, the warning when the prefetch is on but the cache is off (including the helper-socket case), and the module doc. AC5's "existing tests unchanged" is the regression check: `tests/playwright_cache.rs` and the other suites stay green.
- The two named time limits, and `rm -f` after a timeout (A round 2, finding 4). The consts are not injectable, and a test would have to wait for the limit. The "`rm -f` before each run" half is tested.
- That plain HTTP is refused for a non-loopback host. A refusal cannot be told apart from a connect failure without a routable address.
- The 1 h back-off's length, and the daily interval's default. The tests pin that a back-off is in force and that it beats a due daily check, not its value.
- The code-structure floors: `harvest` is the only store writer, there is no prefetch field on `DockerRuntime`, and there is no `crate::docker` import in `playwright_cache` (A-dup, Phase 7).
- AC6: `docs/fleet-agent.md` (S).

## RED confirmation
Every run used the run's build env and process guard: rustc 1.98.1, uid 1001, and the run's `CARGO_TARGET_DIR`.

**1. Compile RED in the worktree (the real state).** The only errors are the missing contract items:
```
$ cargo test -p gridops-host-agent --test playwright_prefetch
error[E0432]: unresolved import `gridops_host_agent::playwright_cache::Prefetch`      --> tests/playwright_prefetch.rs:60
error[E0425]: cannot find function `prefetch_playwright_browsers` in module `docker`   --> tests/playwright_prefetch.rs:773
error[E0425]: cannot find function `prefetch_enabled` in module `playwright_cache`     (x2) --> :810, :820
error: could not compile `gridops-host-agent` (test "playwright_prefetch") due to 4 previous errors
```
The untouched suites stay green beside it: lib 38, `playwright_cache` 11, `runner_cache` 17, `package_cache` 17, `docker_runtime` 4. `rustfmt --edition 2024 --check` is clean on the new file.

**2. Runtime RED behind the compile RED.** These runs used a scratch copy under `/tmp`, never in the worktree and never staged, and since deleted.

**Stub v1: today's behaviour under the new names.** `prefetch_enabled` is false, the builders do nothing, and the round does nothing. **All 12 fail**, each on its own feature assertion:
```
only_the_value_on_turns_the_prefetch_on                     assertion failed: playwright_cache::prefetch_enabled(Some("on"))
a_newer_version_is_prefetched_and_the_next_prepare_copies_it  the check must read the registry's latest playwright-core once: []
the_prefetch_container_is_hardened_and_sees_only_its_own_folder  the bump must start a dry-run container and an install container: []
a_version_whose_browsers_the_store_has_installs_nothing     a version the store already has must start one dry-run container and no install: []
the_kinds_asked_for_are_the_ones_the_store_holds            a store of [chromium-1228, …, webkit-2200] must start a dry run: []
a_new_revision_in_runner_folders_triggers_one_check         the start-time check must read the registry: []
a_sighting_during_a_prefetch_does_not_start_a_second        the start-time check never reached its dry run
a_failed_registry_read_is_logged_and_backs_off              with the daily check due every millisecond, two good rounds must read the registry twice: []
a_failed_install_stores_nothing_and_backs_off               the check must have reached the install: []
a_dry_run_that_fails_or_names_no_folder_…_backs_off         a dry run that names no folder must not be followed by an install: []
with_no_runner_image_yet_the_check_…_backs_off              with the runner image known, the next agent's start-time check must start the dry run: []
an_unsafe_or_oversized_registry_answer_starts_no_container  a good answer must start the dry run of that version: []
```
The first draft of the no-image test **passed** against v1, because "no container" is also what doing nothing gives. That is not a valid RED. A positive control was added (a fresh agent with a known image starts the dry run), and the test now fails as above.

**Stub v2: a minimal implementation of the contract** (about 250 lines in the scratch copy).
- It calls `harvest`, `make_readable`, `remove_runner_folder`, `shared_folder` and `remove_container` as they are, and has a reqwest client with timeouts, a User-Agent and a 1 MiB bound.
- Result: **12 passed, 0 failed** (about 4 s), in 5 runs in a row with no flake. So the suite and its stand-ins can be satisfied.
- `cargo clippy -p gridops-host-agent --test playwright_prefetch -- -D warnings` reports nothing in the test file.

**Mutations of stub v2: 26 applied. The 25 harmful ones were all caught**, each by the test meant to catch it. The one harmless form is explained below the table.

| Mutation | Caught by |
|---|---|
| no `make_readable` before the harvest | AC1 (the store lacks the two prefetched browsers) |
| make readable and harvest after a failed install | failed install ("must store nothing, partial or not") |
| prefetch folder kept | AC1, AC2, failed install, dry-run failure |
| leftover `prefetch/` child not removed | AC2 |
| a dry run naming no folder read as "nothing missing" | dry-run failure (no warning, no back-off) |
| no back-off after a failure | registry, install, dry-run and no-image tests |
| no single-flight flag | sighting during a prefetch (2 reads, 2 containers) |
| no sighted set (every round with a lacking revision triggers) | AC3 |
| a sighting that ignores the store | AC3 ("only what the store has must not trigger") |
| version not validated | unsafe answer (`1.64.0; touch /pwned`) |
| unbounded body | unsafe answer (32 MiB) |
| empty kinds still start a dry run | kinds (`ffmpeg-1011` alone) |
| `chromium` asked twice | kinds and AC1 |
| an unmapped store name passed as a kind | kinds |
| ffmpeg asks for a kind | kinds and AC1 |
| `--network none` | hardened |
| runs as root | hardened |
| no memory limit | hardened |
| no `rm -f` before the install | hardened |
| an extra `-v` mount | hardened |
| runner label on the container | hardened |
| no image treated as success | no image (no back-off) |
| always installs | AC2, AC3, single flight |
| parser keeps any last path component | dry-run failure (an install followed) |
| version through `sh -c` | AC1, hardened, kinds and 4 more |

Note on mutation 2: its first form (harvest after a failed install, *without* `make_readable`) was not caught. The stand-in's mode-000 `deb.deps` already makes the harvest refuse. That form is harmless, so the mutation was strengthened to the harmful form, which is caught.

**Target-dir hygiene.** The scratch copy shared the run's `CARGO_TARGET_DIR`, and Cargo then ran the scratch-built test binary for the worktree. `cargo clean -p gridops-host-agent` cleared that. The compile RED above was taken after it.

## Notes for F
- **The round must not block on a running check.** The single-flight test releases the first check's dry run only 500 ms after the second round starts. A second round that waits for the first, then checks, counts 2 reads.
- **The sighted set:** a revision triggers a check once. It does not trigger again while the store still lacks it, whatever the number of runners or rounds. A new revision triggers once more. The tests do not fix what happens to a sighting that arrives during a check or during a back-off.
- **The order inside a check is yours**: the image, the kinds, then the registry read. The tests assert "no container", never "no registry read", for no image, empty kinds and unsafe answers. AC1 and the back-off tests count registry reads.
- **Logging:** each failure is a WARN containing `Playwright cache:`. A failed registry read names the status (`500`), and a failed install names Docker's stderr (`ENOSPC` here), so log `{error:#}`. The test does not fix the no-image log level.
- **Body bound:** anything under 32 MiB passes. The real document is a few KB, and the scratch stub used 1 MiB.
- **Container user:** any explicit non-root `--user`. `-e HOME=…` for npm's cache is allowed, since every `-e` only has to be `NAME=value`.
- **`rm -f` of the fixed name** must come before *each* run. The test reads the call log for `rm -f <name>` (or `rm --force`), then a `run … --name <name> …` (`--name=<name>` also works).
- **Clippy:** `--lib` already fails on clean code (`helper.rs`, `native.rs`; noted on #304). AC-level linting is `--workspace --all-targets` at T-green.

## Ready for F
RED is valid. Each of the 12 new tests fails before the feature, for the right reason:
- in the worktree, the only errors are the 4 missing-contract errors, and the untouched suites stay green;
- behind that, against today's behaviour (stub v1), each test fails on its own feature assertion.

A minimal implementation passes all 12, and 25 plausible wrong implementations are each caught. F may implement against these tests.
