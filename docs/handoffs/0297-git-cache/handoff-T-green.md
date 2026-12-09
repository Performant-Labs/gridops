# Handoff-T-green: Phase 7 - Per-machine Git cache for ephemeral runners (#297)

**Date:** 2026-12-09
**Branch:** feat/297-git-cache (head 7d8cdd2, F's implementation)
**Issue:** #297
**Handoff-F reviewed:** docs/handoffs/0297-git-cache/handoff-F.md
**Handoff-T-red:** docs/handoffs/0297-git-cache/handoff-T-red.md

## GREEN confirmation
All commands ran through the run's build env and process guard.
```
cargo test -p gridops-host-agent --locked
  lib 30 ok; dispatch 8 ok; docker_gitlab 11 ok (incl. a_gitlab_runner_never_gets_the_git_cache);
  docker_runtime 3 ok (incl. a_github_runner_gets_the_git_cache_through_its_environment_and_only_the_ca_certificate);
  git_cache 7 ok; version 1 ok
```
No test was edited or repaired in this phase; F flagged none as wrong and none failed.

**Spot-check that the tests pin behavior** (mutations applied in a scratch copy of the tree under `$TMPDIR`, removed afterwards; the worktree is untouched):
- Authorization check skipped (`match Authorization::Allowed`): `a_token_github_refuses_is_refused_as_github_answers_and_nothing_comes_from_the_mirror` and `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` FAIL.
- Refresh serialization removed (each job gets its own refresh mutex): `concurrent_fetches_of_one_missing_commit_share_one_refresh` FAILS with "6 concurrent fetches caused 5 refreshes". The other six pass, so the test is isolated to AC4.
- (From T-red) a pass-through-only proxy fails all end-to-end tests at their own assertion.

## Tier 1 results
| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS (clean) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (exit 0) |
| `cargo test -p gridops-host-agent --locked` | PASS (above) |
| `cargo test --workspace --locked` | First run: one failure, `gridops-api fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` ("one live reading for all three"). It is a timing test in code this diff does not touch (`git diff master -- crates/gridops-api` is empty). Alone it passed 3 of 3; a second full `--no-fail-fast` workspace run showed no failure. Flaky under load, not related to #297. PASS, noted below. |
| Server start / API smoke | N/A as a deployed server; the e2e tests start the real listener and the stand-in GitHub, and F's probe covered real GitHub. |

## Tier 2 results
- Test coverage: each AC has a test (below). PASS.
- Test quality: each test names one behavior; fixtures are shared, no duplicated tests; tiers are the cheapest sufficient (a unit test for `mirror_path`, integration for `docker create` arguments, e2e only where AC3 needs real `git`). Suite size is proportionate to a new network-facing module. PASS.
- Type safety / lints: workspace lints (no `unwrap`/`expect`/`panic`/`unsafe`) hold; grep of `git_cache/` finds no `unwrap()`, `.expect(` or `allow(`. PASS.
- Error handling: a 401/403/404 is relayed, an unreachable upstream gives a 502 (as without the cache), an upload-pack with no output or a failed refresh passes through. 401 and 404 paths tested; 502 and failed-refresh paths are not (advisory). PASS.
- Data integrity: mirror created by staging then rename; per-mirror refresh mutex and access RwLock; `mirror_path` validated (AC5, tested). PASS.
- API contract: `info/refs` and `ls-refs` always pass through; only `CONNECT github.com:443` accepted; servable requests are an allow-list. PASS.
- Security: the auth check runs before any refresh or serve and is keyed by SHA-256 of header and repository (the mutation above proves the test catches its removal; the READER-on-`acme/secret` case catches a header-only key). The header is a sensitive `HeaderValue`/`SecretString`, reaches the child only through env, and no token is in a log, argv or file (test). CA key is 0600, only `ca.pem` is mounted read-only. PASS.
- Migration safety: no schema; `Cargo.lock` change is one line. PASS.
- Playwright: not used by this project's change. N/A.
- Evidence appendix: `evidence.md` has 3 entries. I checked the GitLab early return (`docker.rs:157-161`) and the systemd excerpt (`deploy/systemd/gridops-host-agent.service`) against source and they match verbatim. The `docker.rs:951` excerpt is a doc-comment that matches source. The tests rely on no further unchanged-code fact. PASS.
- F's results cross-checked: every command F reported gave the same result here.

## Acceptance criteria status
1. Setting unset leaves `docker create` unchanged: PASS (`a_runner_container_is_created_with_the_flags_its_image_needs` extended; `a_github_runner_gets_the_git_cache...` compares with and without the cache).
2. Four `GIT_CONFIG_*` values and a read-only CA-certificate mount only: PASS (`a_github_runner_gets_the_git_cache_through_its_environment_and_only_the_ca_certificate`; GitLab: `a_gitlab_runner_never_gets_the_git_cache`).
3. End-to-end with real git: PASS (`a_shallow_fetch_is_served_from_the_mirror_and_its_repeat_never_reaches_github`, `a_commit_pushed_after_the_mirror_was_filled...`, `a_token_github_refuses...`, `a_fetch_without_depth_1_is_passed_through_to_github`).
4. Concurrent fetches cause one refresh: PASS (`concurrent_fetches_of_one_missing_commit_share_one_refresh`; mutation-checked).
5. Names outside GitHub's character set refused: PASS (`owner_and_repository_names_outside_githubs_character_set_are_refused`).
6. No token in log, argv or file: PASS (`no_token_reaches_a_log_line_a_childs_arguments_or_a_file`).
7. clippy and workspace tests: PASS (see the flaky unrelated api test below).
8. `docs/fleet-agent.md` documents the feature and settings: PASS (Git cache section at line 423, settings rows at 307-308, systemd drop-in at 500).

## Blocking issues
None.

## Advisory notes
- Coverage holes F listed and I confirm: the gzip request path (the one that matters for persistent runners with long `have` lists), the 5-minute TTL, hourly maintenance and LRU eviction, the `main.rs` wiring and the `is_up` gate, a `filter`/`deepen-since` pass-through. S and the diff gate should read these.
- `gridops-api` `concurrent_misses_on_every_window_share_one_live_reading` is timing-sensitive and failed once under full workspace load. It passes alone and on a re-run; it is unrelated to this change and worth its own issue if it recurs in CI.
- A job-level `env: GIT_CONFIG_COUNT` bypasses the cache (goes to GitHub directly); the docs do not mention it.
- No UI surface: U is N/A.
