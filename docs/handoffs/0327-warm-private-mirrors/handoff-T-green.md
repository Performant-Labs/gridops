# Handoff-T-green: Phase 7 - Warm private Git cache mirrors with an in-memory GitHub App token (#327)

**Date:** 2026-12-11
**Branch:** feat/327-warm-private-mirrors (HEAD d0fc723, F's commit)
**Issue:** #327
**Handoff-F reviewed:** docs/handoffs/0327-warm-private-mirrors/handoff-F.md
**Handoff-T-red:** docs/handoffs/0327-warm-private-mirrors/handoff-T-red.md

## GREEN confirmation

F did not touch `crates/gridops-host-agent/tests/git_cache.rs` or `Cargo.toml` (the diff from the T-red commit 86fd502 holds only production files, docs and handoffs), so the suite is the one authored at RED. F flagged no wrong tests.

- `cargo test -p gridops-host-agent -p gridops-core --locked`: every target ok. Host agent lib 38 passed; `tests/git_cache.rs` 44 passed, 0 failed (37 existing + 7 new).
- `cargo test --workspace --locked`: every target ok, 0 failed (largest: 451 passed, 1 ignored, a pre-existing ignore).
- Spot-check that the tests pin behavior: I temporarily changed `warm.rs` so the listing got `None` instead of the App's header (the no-credential fallback). 5 of the 7 new tests failed (AC1, AC2, AC3, renewal, failed-mint). The change was reverted (`git status` clean).

## Tier 1 results

All through the run's build-env and process guard.

| Check | Result |
|---|---|
| `cargo fmt --all --check` | PASS (FMT-OK) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (the allowed lint is the pre-existing toolchain lint on two `native.rs` functions, as at RED) |
| `cargo test -p gridops-host-agent -p gridops-core --locked` (F's command) | PASS, matches F's numbers (38 lib, 44 git_cache) |
| `cargo test --workspace --locked` | PASS |
| Server start / API smoke | N/A: no endpoint or UI changed; the e2e git_cache tests start the real cache against a stand-in GitHub with real `git` |

## Tier 2 results

- **Coverage per criterion:** PASS (see below).
- **Test quality:** PASS. Each test names one behavior and fails in its own assertion (RED showed that). Five e2e tests cover behavior that only exists in the interplay of timer, listing and real `git fetch`; the settings and docs tests are the cheapest tier. No duplicate found: AC2 and AC3 both run the leak scan, but on different premises (a clean run and a refused run). Proportionate.
- **Type safety:** PASS. No `any`-style escapes. `App` and `Token` have no `Debug`; secrets held as `SecretString`.
- **Error handling:** PASS. Failed mint, 401/403/404 to the token and bad settings are each tested; none skip-until-restart.
- **Security:** PASS. Header set sensitive on the listing; fetch uses the env-only `http.extraheader`; mint errors and key warnings carry neither key, JWT nor token (`check_app_key` drops the parser error; read error shows only `ErrorKind`); `contents: read` is always asked for; the token holder goes to `warm::run` only.
- **Ruling 1 structure:** PASS. No `jsonwebtoken` in `crates/gridops-host-agent/Cargo.toml`; no `app_jwt` or `AppClaims` in the agent; core has the single `mint_installation_token`.
- **Migration/data integrity:** N/A (no schema).
- **Playwright:** N/A (no web UI; the project's suite is Rust).
- **API contract:** PASS. Mint request matches reading 3; header form matches reading 4.
- **Evidence appendix:** F's `evidence.md` covers the unchanged-code facts the tests lean on (env-only extraheader, `command()`, credential pass-through, failure warning, backoff). The tests add no further fact from unchanged source.

## Acceptance criteria status

- AC1 private repo a job used is warmed with the App token: PASS, `a_private_repository_a_job_used_is_warmed_with_the_app_token`.
- AC2 no token or key in a file, mirror config, runner argument or log: PASS, `no_app_token_or_key_reaches_a_file_a_mirrors_config_a_runner_or_a_log_line`.
- AC3 401/403/404 backs off, retried, no leak: PASS, `a_401_403_or_404_to_the_app_token_backs_off_is_retried_and_leaks_nothing`.
- Renewal before expiry: PASS, `the_app_token_is_renewed_before_it_expires`.
- Failed mint backs off, no credential-less fallback: PASS, `a_failed_mint_backs_off_and_no_warm_up_goes_without_the_token`.
- Settings all-or-nothing, key never logged: PASS, `the_app_settings_are_all_or_nothing_and_a_wrong_one_is_named_never_the_key`.
- Settings and key source documented: PASS, `the_app_settings_and_the_keys_source_are_documented`.
- Without the App (#326 unchanged): PASS, the 37 existing tests and `listable_tests`.

## Blocking issues

None.

## Advisory notes

- Not pinned by any test (F said so; structural checks are A-dup's): the 60 s mint bound, one mint under contention, `set_sensitive(true)`. Read in the code; all present.
- The mint's non-success body (first 500 chars of GitHub's reply) goes into the error and the warning. GitHub's error body does not echo credentials; acceptable.
- Finding 8's commented `LoadCredential` example in the systemd unit was not added; the docs carry it.
- U is N/A: no UI surface.
