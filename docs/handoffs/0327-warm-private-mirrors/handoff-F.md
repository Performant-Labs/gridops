# Handoff-F: Phase 6 - Warm private Git cache mirrors with an in-memory GitHub App token

**Date:** 2026-12-11
**Branch:** feat/327-warm-private-mirrors (on 86fd502, the T-red commit)
**Issue:** #327

## What was done

- `crates/gridops-core/src/github.rs`:
  - adds `pub async fn mint_installation_token(http, api_url, app_id, &SecretString key, installation_id, &body) -> Result<MintedToken>`, which needs no `Config` (ruling 1);
  - adds `pub struct MintedToken { token: SecretString, expires_at: SystemTime }` and `pub fn check_app_key(&SecretString)`;
  - moves the API headers into a free `api_request`, which `GitHubClient::api_request` now calls. The new function reuses `app_jwt`, `InstallationToken` and `API_VERSION` where they are.
- `crates/gridops-host-agent/src/git_cache/app.rs` (new, private module):
  - `pub struct App`: opaque, no `Debug`, holds the key as a `SecretString`;
  - `pub fn app_settings(..) -> Option<App>`: all or nothing, warns naming the setting at fault, never logs the key;
  - `pub(super) struct Token`: the in-memory holder. It mints on demand under a tokio mutex, renews with less than 5 minutes left, bounds each mint to 60 s and always asks for `contents: read`. It returns the whole `Basic base64(x-access-token:<token>)` header value.
- `crates/gridops-host-agent/src/git_cache/mod.rs`:
  - `mod app`; re-exports `App` and `app_settings`;
  - `GITHUB_API`, the `app` and `app_api` fields of `Config`, `Config::with_app` and `Config::with_app_api`;
  - `start` builds the `Token` only when warming is on, and passes it to `warm::run` only;
  - module doc updated.
- `crates/gridops-host-agent/src/git_cache/warm.rs`:
  - `run`, `start_due` and `warm` carry `Option<Arc<Token>>`;
  - `warm` gets the header first, and a failed mint is `Outcome::Failed`;
  - the header goes to `Proxy::list` and `Store::warm`;
  - the module doc and the refusal log text are updated.
- `crates/gridops-host-agent/src/git_cache/proxy.rs`:
  - `Proxy::list` takes `credential: Option<&SecretString>` and sends it as a sensitive `Authorization` header on both listing requests;
  - `listable_with(status, credentialed)` wraps the unchanged `listable`;
  - docs updated.
- `crates/gridops-host-agent/src/git_cache/store.rs`: `Store::warm` takes `credential: Option<&SecretString>` and hands it to the existing `refresh(.., By::Warm)`. Docs updated.
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`: one doc sentence no longer says the warm-up uses no credential.
- `crates/gridops-host-agent/src/main.rs`: reads the three settings through `git_cache::app_settings` and applies `with_app`. Module doc lists the settings.
- `docs/fleet-agent.md`:
  - three Settings rows;
  - warm-up bullet, log lines, Security;
  - a new "Warm private repositories with a GitHub App" section: `LoadCredential=` with `%d`, macOS, all-or-nothing warnings, the one-installation note, and the native-trust caveat.

## Design decisions

- **Refusal classification (ruling 4).**
  - A asked for `listable` to be "told whether a credential was sent", but the lib's `listable_tests` call `listable(status)` and must stay unchanged (T's reading 8).
  - So `listable` keeps its signature, and is still the one classifier for the no-credential case.
  - A three-line `listable_with(status, credentialed)` returns `Failed("GitHub answered {status} to the App's token")` for any non-success when a credential was sent, and otherwise defers to `listable`.
  - With the App, `Unlisted::Refused` is therefore never produced, and `warm.rs`'s skip-until-restart path is unreachable.
- **The mint happens before the listing, in `warm`.** A failed mint sends `Outcome::Failed` and nothing goes to GitHub. That is the "never without the token" rule, and `a_failed_mint_backs_off_…` pins it.
- **Renewal margin is core's 5 minutes.**
  - With the renewal test's 5 s tokens, every warm-up mints, which is correct: a token is never used past its expiry.
  - With GitHub's 1 h tokens, one token is shared by every mirror's warm-ups for 55 minutes.
  - The `Instant` expiry is computed from `expires_at - SystemTime::now()` at mint time.
- **`MintedToken.expires_at` is a `SystemTime`**, not a `chrono` type. The agent then needs no `chrono` dependency (it has it only as a T dev-dependency).
- **The key check** signs a throwaway JWT with core's `app_jwt`. jsonwebtoken's `from_rsa_pem` only checks the PEM armour, so this is what catches a key that does not parse. The warning never includes the parser's error, because a base64 error can quote a byte of the key. It also never includes a read error's text beyond `ErrorKind`.
- **Blank settings count as unset**, as `seconds_setting` treats them. T left this unpinned.
- **I did not route `GitHubClient::installation_token_with_credentials` or `scoped_installation_token` through the new function.** A made this optional. Leaving them alone keeps the manager's paths and their faked `access_tokens` tests untouched. The only change to the manager side is `api_request` delegating to the free function, with the same URL, bearer and headers.
- **`Token::new` failing makes `start` fail.** It can only fail on an unreadable `upstream_ca` or a client build error, and `Proxy::new` fails on the same thing first.

## Reuse / extend-vs-new

- Extended, as A's rulings named:
  - `gridops_core::github`: `app_jwt`, `InstallationToken`, `API_VERSION` and the headers, reused and not copied;
  - `Proxy::list`, `Store::warm` → `refresh` → `fetch`'s `http.extraheader` env path;
  - `warm::run`, `Config` builders, `seconds_setting`'s pattern for `app_settings`.
- The one new module, `git_cache/app.rs`, is what ruling 2 asked for ("A new private module in `git_cache/` owns the holder … e.g. `app.rs`").
- Ruling 1 floor:
  - no `jsonwebtoken` in `crates/gridops-host-agent/Cargo.toml` (untouched by F);
  - no second `app_jwt`, `AppClaims`, `InstallationToken` or API-version constant in the agent;
  - no `GitHubClient` or `gridops_core::Config` built in the agent.
- No `list_with_token`, `warm_private` or other parallel path.

## Architecture notes for A

- **Shared code:** `gridops-core/src/github.rs` gets a new public function and type, and a private `api_request` free function. `GitHubClient`'s behaviour is unchanged.
- **New public API in `gridops_host_agent::git_cache`:** `App`, `app_settings`, `Config::with_app`, `Config::with_app_api`.
- **Changed `pub(super)` signatures:** `Proxy::list`, `Store::warm` and `warm::run`.
- **Token placement:** the `Token` is never a field of `Store`, `Proxy`, `Serving` or `Handle`. It lives only in the warm-up task and each warm-up's spawned future. It never reaches `ready`, `servable`, `rebuild`, `verify` or `maintenance`.
- **Dependencies:** no new crates. `Cargo.lock` was not touched by F.

## Deviations from spec / wireframe

`listable` was not given a credential flag. It is wrapped by `listable_with` instead, because `listable_tests` pin its signature (see Design decisions). The behaviour is the same as ruling 4. No other deviations, and no wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)

Every command was run through the build-env and process guard.

```
cargo fmt --all --check                                   -> FMT-OK
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 33.88s
```

(The allowed lint is a toolchain lint on two pre-existing `native.rs` functions, the same allowance T used at RED.)

```
cargo test -p gridops-host-agent -p gridops-core --locked
  gridops_host_agent lib:  test result: ok. 38 passed; 0 failed
  tests/git_cache.rs:      test result: ok. 44 passed; 0 failed; ... finished in 26.69s
  (every other host-agent and core test target: ok, 0 failed)
cargo test -p gridops-host-agent --locked --test git_cache   (second run)
  test result: ok. 44 passed; 0 failed; ... finished in 23.91s
```

T's 7 new tests pass:
- `a_private_repository_a_job_used_is_warmed_with_the_app_token`
- `no_app_token_or_key_reaches_a_file_a_mirrors_config_a_runner_or_a_log_line`
- `a_401_403_or_404_to_the_app_token_backs_off_is_retried_and_leaks_nothing`
- `the_app_token_is_renewed_before_it_expires`
- `a_failed_mint_backs_off_and_no_warm_up_goes_without_the_token`
- `the_app_settings_are_all_or_nothing_and_a_wrong_one_is_named_never_the_key`
- `the_app_settings_and_the_keys_source_are_documented`

The 37 existing tests also pass, `a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once` among them, and so do `listable_tests`.

## Evidence appendix

`docs/handoffs/0327-warm-private-mirrors/evidence.md`. It covers:
- the `http.extraheader` env path;
- `command()` stripping `GIT_*`;
- `refresh` passing the credential to `fetch`;
- the failure warning with `{error:#}`;
- the backoff doubling.

## Tests that look wrong (for T)

None.

## Known issues

- **Scope cap considered:** 8 production files plus docs, which is over the ~6-file guide. I did not split, because:
  - this is one feature with one test suite that cannot go GREEN in parts;
  - A's Phase 3 plan fixed the file set;
  - two of the files (`maintenance.rs`, `main.rs`) are doc and wiring lines.
- **Not done (optional items):**
  - a commented `LoadCredential` example in `deploy/systemd/gridops-host-agent.service` (finding 8; the docs carry the drop-in);
  - refusing a key file under the state directory (finding 7, left to S).
- **Not pinned by any test (A-dup checks these structurally):** the 60 s mint bound, the one-mint mutex under contention, and `set_sensitive(true)`.

## Files changed

- `crates/gridops-core/src/github.rs`
- `crates/gridops-host-agent/src/git_cache/app.rs` (new)
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/warm.rs`
- `crates/gridops-host-agent/src/git_cache/proxy.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
