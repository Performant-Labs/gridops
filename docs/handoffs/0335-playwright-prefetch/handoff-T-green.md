# Handoff-T-green: Phase 7 - Prefetch new Playwright browser revisions into the browser cache (#335)

**Date:** 2026-12-11
**Branch:** feat/335-playwright-prefetch
**Issue:** #335
**Handoff-F reviewed:** docs/handoffs/0335-playwright-prefetch/handoff-F.md
**Handoff-T-red:** docs/handoffs/0335-playwright-prefetch/handoff-T-red.md

## GREEN confirmation
`cargo test -p gridops-host-agent` (run's build env and process guard): every suite passes, 0 failed.
lib 38; dispatch 13; docker_gitlab 11; docker_pull 4; docker_runtime 4; git_cache 44; package_cache 17;
playwright_cache 11; **playwright_prefetch 12/12**; runner_cache 17; version 1.
F said "Tests that look wrong: None"; no test was changed in this phase.

Spot-check (mutation): commenting out the `make_readable` call before `harvest` in `docker.rs` (prefetch path) made
`a_newer_version_is_prefetched_and_the_next_prepare_copies_it` FAIL (the other 11 passed), so the suite does
pin A's ruling 3 (harvest only after make_readable; the stand-in install writes `deb.deps` at mode 000).
The mutation was reverted (`git checkout` of docker.rs; tree clean).

## Tier 1 results
- `cargo test -p gridops-host-agent`: PASS (above); matches F's reported results.
- `cargo fmt --all -- --check`: exit 0, PASS.
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (CI's gate): finished, exit 0, PASS.
- Server start / API smoke: N/A (host-agent library + binary; behaviour covered by the integration tests with a fake registry and fake docker).

## Tier 2 results
- Coverage per acceptance criterion: PASS (table below).
- Test quality: 12 tests, each names one behavior, at integration tier except the pure parser (unit); no duplicates found; proportionate to the change. PASS.
- Type safety / error handling: no `unwrap()`/`expect(` in `prefetch.rs`; `Version` is a validated newtype; failures are logged and never returned. PASS.
- Layering (A's rulings): `playwright_cache` does not import `crate::docker` (only rustdoc links); `DockerRuntime` has no prefetch field; `harvest` is called unchanged after `make_readable`; no rename/manifest write in `prefetch.rs`. PASS.
- Security: version validated (semver chars, leading digit, 64 bytes) and passed as argv; 1 MiB bounded body; plain HTTP only on loopback; container hardened (`--cap-drop ALL`, `no-new-privileges`, non-root user, one mount, no socket) and tested by `the_prefetch_container_is_hardened_and_sees_only_its_own_folder`. PASS.
- Migration safety: none (no schema change). N/A.
- Evidence appendix: `evidence.md` entries re-checked against source (`docker.rs` 1091-1095, 990-998, 817-822, 2545-2552): excerpts match verbatim. PASS.
- Playwright (project e2e): N/A for this Rust-only change.

## Acceptance criteria status
1. Newer version prefetched, next Prepare copies it: PASS (`a_newer_version_is_prefetched_and_the_next_prepare_copies_it`).
2. Store already has the browsers: one dry run, no install: PASS (`a_version_whose_browsers_the_store_has_installs_nothing`).
3. Runner-folder sighting triggers one check: PASS (`a_new_revision_in_runner_folders_triggers_one_check`, `a_sighting_during_a_prefetch_does_not_start_a_second`).
4. Failures logged, back off, nothing partial stored: PASS (`a_failed_registry_read_...`, `a_failed_install_...`, `a_dry_run_that_fails_...`, `with_no_runner_image_yet_...`, `an_unsafe_or_oversized_registry_answer_...`).
5. Setting off / cache off: no registry read, no container: PASS for the parser (`only_the_value_on_turns_the_prefetch_on`) and by existing suites staying green; the `main.rs` spawn/warn is untested (binary), reviewed by reading `start_playwright_prefetch` (main.rs:624-640): it warns and returns when the cache is off.
6. `docs/fleet-agent.md` documents setting, downloads, timing, logs, failures: present (Settings row line 361, new subsection ~line 1213, sweep items); content is S's to judge.

## Blocking issues
None.

## Advisory notes
- Untested by design (as in the RED handoff): the 5 min / 1 h time limits and `rm -f` after a timeout; plain-HTTP refusal for non-loopback hosts; the length of the 1 h back-off; the `main.rs` loop wiring.
- Runtime matters not verifiable headlessly (F's Known issues): `npx` on PATH of the remembered image, `HOME=/tmp` for a uid absent from the image's passwd, and the real Playwright 1.63+ dry-run format. A mismatch surfaces as a warning plus back-off, never a silent pass.
- `git diff master` is noisy (master has moved); the change itself is the 8 files in `git diff 6c5b614 HEAD`.
