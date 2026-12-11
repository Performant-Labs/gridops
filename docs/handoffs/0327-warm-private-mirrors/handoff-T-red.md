# Handoff-T-red: Phase 4 - Warm private Git cache mirrors with an in-memory GitHub App token (#327)

**Date:** 2026-12-11
**Branch:** feat/327-warm-private-mirrors (HEAD 8ab6243, the A commit on 1fe1ba6)
**Brief / wireframe reviewed:**
- `docs/handoffs/0327-warm-private-mirrors/brief.md` (the spec: issue #327's body and the operator rulings)
- `docs/handoffs/0327-warm-private-mirrors/handoff-A.md` (PASS; rulings 1 to 6 and findings 7 and 8 shape these tests)
- No wireframe (no UI surface).

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), with 0 block findings and 8 warn findings, 6 of them rulings. The tests below apply rulings 2 to 6 and finding 7. Ruling 1 (no second JWT signer in the agent) is structural; A-dup checks it at Phase 7.

## Readings F must implement against

These form the contract, and a test pins each one. The names follow A's examples (ruling 6), as #323's T did. F may not rename them without routing the change back to T.

1. **The public API** (`gridops_host_agent::git_cache`):
   - `pub fn app_settings(app_id: Option<&str>, installation_id: Option<&str>, key_file: Option<&str>) -> Option<App>`, synchronous, modelled on `seconds_setting`. It reads the key file once and returns the App, with the key held as a `SecretString`, or `None`:
     - none of the three set: `None`, with **no log line at all**;
     - all three set, both ids whole numbers and the file an RSA private key in PEM form (the tests write PKCS #1, `BEGIN RSA PRIVATE KEY`, as GitHub gives it): `Some`, with no warning;
     - anything else (one or two missing, an id that is not a number, a key file that is missing or holds no RSA key): `None`, plus a **warning** naming the setting at fault. The warning never contains the key file's content. The function never stops the agent.
   - `pub struct App`: opaque. The tests never name its fields, and they need neither `Debug` nor `Clone`.
   - `Config::with_app(self, app: App) -> Self`.
   - `Config::with_app_api(self, base_url: impl Into<String>) -> Self`, "For tests". The mint goes to `POST {base_url}/app/installations/{installation_id}/access_tokens`. The tests pass `{stand-in}/api`, so a mint sent to the git upstream instead of the API base gets 404. The default is `https://api.github.com`. The minting client must trust `upstream_ca`, as `Proxy::new` does: the stand-in's TLS certificate is signed by the test CA given to `with_upstream`.
2. **Setting names:** `GRIDOPS_AGENT_GIT_CACHE_APP_ID`, `GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID`, `GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE`. Each needs a row in `docs/fleet-agent.md`'s settings table that starts `` | `NAME` | ``. The docs must contain `LoadCredential=` (finding 7). `main.rs` reads the three settings through `app_settings`. That part is untested because `main.rs` is a binary with no tests.
3. **The mint request** (what the stand-in checks, as GitHub does):
   - `POST` with a non-empty `User-Agent` (GitHub's API refuses requests without one).
   - `Authorization: Bearer <JWT>`. The JWT is RS256, signed with the App's key, `iss` = the App id (string or number), `iat` no later than now + 5 s, `exp` in the future and at most 10 minutes away. Core's `app_jwt` (iat −60 s, exp +9 min) passes.
   - A JSON body whose `permissions` equals exactly `{"contents":"read"}` (ruling 5). Other keys, such as `repositories`, are allowed.
   - Anything else is answered 401, 403, 404 or 422 and recorded.
   - The answer is 201 `{"token","expires_at","permissions","repository_selection"}`, with `expires_at` in RFC 3339 form and a `Z` suffix.
4. **The header form** (ruling 3): `Authorization: Basic base64("x-access-token:<token>")`, both on the listing (reqwest) and on the warm-up's `git fetch` (through `fetch`'s existing `http.extraheader` environment path). The stand-in reads only `Basic`.
5. **App mode** (ruling 4): with the App, every request of the cache's own for a mirror carries the App's token, never no credential and never a job's. A 401, 403 or 404 to the token is a failure that backs off (#324's doubling) and is retried, with a warning that names the repository and the status as a number of its own. It never takes #326's skip-until-restart path. A mint that fails is a failed warm-up that backs off; the warm-up never goes to GitHub without the token instead.
6. **The token is held and renewed** (ruling 5): one token is shared across warm-ups and mirrors while it is current. The tests' tokens last an hour, and two mirrors warmed repeatedly must cause exactly **one** mint. A token is never used past its `expires_at`. One that will expire soon is renewed before the next use. Any margin works, provided the token is not used after it expires (A's 5-minute margin passes).
7. **Scope** (ruling 2): a job's own token still decides what the job reads. After `acme/secret` is warmed with the App, `READER` still gets GitHub's 404 for its warmed commit.
8. **Without the App** (#326 unchanged): all 37 existing tests in `tests/git_cache.rs` pass unchanged in their assertions, including `a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once`. So do the lib's `listable_tests`.

## Tests authored

All tests are in `crates/gridops-host-agent/tests/git_cache.rs`.

**Why five are end to end.** AC1 to AC3 and the renewal concern what the cache's own requests to GitHub carry, and when it makes them, while a timer-driven warm-up runs against real `git`. The store, proxy and warm-up are private, and the behaviour only exists in how they interleave with a real fetch. The settings and docs checks are the cheapest tier: the public function and the doc file.

| Test | Pins | Tier |
|---|---|---|
| `a_private_repository_a_job_used_is_warmed_with_the_app_token` | **AC1**, plus readings 5, 6 and 7. Warm interval 400 ms. Neither repository is public. Jobs (`ADMIN`) fetch `acme/widgets` and `acme/secret`, then a commit is pushed to each `main`. Both mirrors must get their commit within 20 s. Every request of the cache's own for either repository after the jobs' fetches must carry the App's token. After 4 more intervals, exactly 1 token has been minted. `READER`'s upload-pack for `acme/secret`'s warmed commit gets 404. | e2e |
| `no_app_token_or_key_reaches_a_file_a_mirrors_config_a_runner_or_a_log_line` | **AC2**, #321-style. After both private mirrors are warmed with the token, `nothing_leaked` scans for every minted token (raw and in base64 `credential()` form), every JWT sent and three lines of the key's PEM body. The scan covers every file under the test's directory except the key's own folder (so the cache root, `git-calls`, the jobs' checkouts and the stand-in's repositories), each mirror's `config --local --list` and `remote -v`, `runner_args()`, and the whole captured log at TRACE level. It also checks that no mirror config and no runner argument contains `credential.` or `extraheader`, and that no log line contains `extraheader` or `credential.helper`. | e2e |
| `a_401_403_or_404_to_the_app_token_backs_off_is_retried_and_leaks_nothing` | **AC3**. The statuses 401, 403 and 404 are tested in turn. While the stand-in refuses the App's tokens with that status, 4 refused warm-up runs must come within 30 s, and the gap after the third must be ≥ 3 intervals (with no backoff it is ≤ 2). A WARN line must name `acme/widgets` and the status (`names_status`: after the timestamp, not part of a longer number, a time or a duration). When the stand-in takes the token again, a warm-up fetches the commit pushed meanwhile within 40 s. Then the AC2 scan runs. | e2e |
| `the_app_token_is_renewed_before_it_expires` | **Design: "renewed before it expires"** (reading 6). Tokens last 5 s and are refused (401) once expired. Commit 1 is warmed with the first token. After that token's `expires_at` + 1 s, commit 2 must be warmed within 20 s. At least 2 mints, and no request carried a token past its expiry. | e2e |
| `a_failed_mint_backs_off_and_no_warm_up_goes_without_the_token` | **Ruling 4**, the error path of minting. The token endpoint answers 500. Counting from after the job's fetch, 4 runs of mint attempts must come within 30 s, with the gap after the third ≥ 3 intervals. Meanwhile the cache must send GitHub nothing of its own for `acme/widgets` (no credential-less fallback). Once mints succeed, a warm-up fetches the commit pushed meanwhile within 40 s. | e2e |
| `the_app_settings_are_all_or_nothing_and_a_wrong_one_is_named_never_the_key` | **Design: "Optional", "the settings … are documented", "the key … never … in a log"** (reading 1). Covers none set (silent), all valid (no warning), and 7 faulty cases, each of which must give `None` and a WARN naming the faulty setting. A planted secret-looking string in the non-key file, and the real key's PEM line, must never be logged. It runs through `rerun()` in its own process with the global `Captured` subscriber (see "Harness notes"). | unit (public API) |
| `the_app_settings_and_the_keys_source_are_documented` | **Design: "The settings and the key's source are documented"** (reading 2), via `include_str!`, as the #323 docs test does. | unit |

**Harness changes (test code only):**
- **`StandInApp`, the stand-in's GitHub App.** It is installed on both repositories and holds the public half of a 2048-bit RSA key generated for each test (the operator ruling: generated keys only). Its token endpoint sits under `/api` and checks reading 3. It records attempts, JWTs, mints and rejection reasons. The test can control it:
  - `failing`: the endpoint answers this status;
  - `refusing`: requests carrying an App token get this status;
  - `lifetime`: how long minted tokens last.

  It also records refused uses and uses past expiry. An App token reads both repositories until its `expires_at`.
- **`Seen.credential`** records what followed `basic` in each request's `Authorization`. `GitHub::own_requests`, `describe` (never prints a credential), `app_token`, `mints`, `refused_runs` and `app_report` read it. `answer()` routes `/api/` to `mint()` before anything else (mints are not in `seen`). For every credential that is not an App token, the access rules are exactly as before.
- **`app_fixture`** builds the fixture with the App, the way the agent would:
  - it calls `app_settings(Some(APP_ID), Some(INSTALLATION_ID), Some(<key file>))`;
  - the key file is 0600, in a 0700 folder `run.dir/app` outside the state directory;
  - then it applies `.with_app(..).with_app_api("{base}/api")`.

  `fixture_with` is unchanged for its callers; both go through `build(run, with_app, configure)`.
- **`Fixture`** gains `secret_repository` (to push to `acme/secret`), `app_dir` and `app_key`. `mirror_has` and `until_mirror_has` become wrappers over the new `mirror_of_has` and `until_mirror_of_has(repo, …)`.
- **New helpers:** `unauthorized()`, `app_key()`, `jobs_use_both`, `warmed_both`, `nothing_leaked`, `names_status`, and `app_settings_cases` for the settings test.
- **`Cargo.toml` `[dev-dependencies]`:** `chrono` (workspace; the stand-in's `expires_at`) and `rsa = 0.9` with `getrandom`, the same line as `gridops-api` and `gridops-reconciler`. JWT verification uses the crate's existing `sha2` 0.10. `Cargo.lock` gains only the two dependency edges on `gridops-host-agent`; there are no new packages. **No `jsonwebtoken` in the host agent's manifest**, which keeps ruling 1's floor.
- **Existing tests:** all 37 are unchanged in their assertions.

## RED confirmation

**On the tree as committed** (8ab6243 plus these test files), the test target does not compile. Every error is the #327 API from reading 1, and nothing else:

```
cargo test -p gridops-host-agent --locked --test git_cache --no-run
error[E0425]: cannot find function `app_settings` in module `git_cache`   (fixture, and the settings test)
error[E0425]: cannot find function `app_settings` in module `git_cache`
error[E0599]: no method named `with_app` found for struct `gridops_host_agent::git_cache::Config` in the current scope
error: could not compile `gridops-host-agent` (test "git_cache") due to 3 previous errors
```

(`with_app_api` is reported once `with_app` exists, because it is chained after it.) `cargo test -p gridops-host-agent --locked --lib git_cache` passes (7 passed). `cargo fmt --check -p gridops-host-agent` is clean.

**Behavioural RED.** A compile error alone proves only that the API is missing. To show that each test fails on the behaviour, I ran the suite on a scratch copy of the tree under `/tmp` (since removed). It differs only in having the API as no-op stubs:
- `app_settings` returns `Some` whenever all three settings are set, with no checks and no warnings;
- `with_app` and `with_app_api` return `self`.

Results:
- `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` is clean. The allowed lint is a toolchain lint on two pre-existing `src/` functions, also allowed in #323's RED.
- `cargo test -p gridops-host-agent --locked --test git_cache` gives `test result: FAILED. 37 passed; 7 failed` in 32.6 s. All 37 existing tests pass. Each of the 7 new tests fails on its own assertion:

| Test | Failing output (verbatim) | Why it is the right reason |
|---|---|---|
| AC1 `a_private_repository_a_job_used_is_warmed_with_the_app_token` | `Error: the stand-in App's token endpoint was asked 0 time(s) and minted 0 token(s); it turned requests down because: []` / `Caused by: no warm-up fetched main's new head into the mirror of private acme/widgets within 20s` | With no App, the credential-less warm-up gets 401 and #326 skips the private mirror. Nothing asks for a token. |
| AC2 `no_app_token_or_key_reaches_…` | the same two lines | The premise (warm-ups with the token) fails, so the scan cannot pass vacuously. `nothing_leaked` also refuses to run with no minted token. |
| AC3 `a_401_403_or_404_to_the_app_token_…` | `Error: 0 warm-up(s) of acme/widgets with the App's token were refused with 401 in 30s; expected 4. the stand-in App's token endpoint was asked 0 time(s) …` | No warm-up carries an App token. |
| Renewal `the_app_token_is_renewed_before_it_expires` | `Error: the stand-in App's token endpoint was asked 0 time(s) …` / `Caused by: no warm-up fetched main's new head into the private mirror with the App's first token within 20s` | No App token at all. |
| Ruling 4 `a_failed_mint_backs_off_and_no_warm_up_goes_without_the_token` | `Error: 0 warm-up(s) of acme/widgets asked the App's token endpoint in 30s while it failed; expected 4` | Nothing mints. The credential-less listing that happens instead is what the test forbids. |
| Settings `the_app_settings_are_all_or_nothing_…` | `Error: no key file: no warning names GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE; the log:` (empty) | The stub neither checks nor warns. |
| Docs `the_app_settings_and_the_keys_source_are_documented` | `Error: docs/fleet-agent.md's settings table has no row for GRIDOPS_AGENT_GIT_CACHE_APP_ID` | The settings are not documented. |

## The GREEN path, checked (so the RED is achievable)

A RED that no correct implementation can pass is not a contract. On scratch copies (all under `/tmp`, all since removed), I checked the following:

- **The stand-in App's controls**, with a throwaway probe test:
  - A JWT signed by `jsonwebtoken` exactly as core's `app_jwt` signs it (RS256, iat −60, exp +540, iss as a string) is accepted, with `{"repositories":[…],"permissions":{"contents":"read"}}`.
  - A wrong `iss`, a JWT signed with another key, a missing User-Agent, a body of `{}` and `contents: write` are each turned down with their reason recorded.
  - The minted token reads private `acme/secret` through git's `http.extraheader` (`ls-remote`) and through a reqwest `Basic` header; with no credential the stand-in answers 401.
  - `refusing` answers 401, 403 and 404; `failing` answers 500.
  - A 2-second token reads, then once expired is refused and recorded.
  - `names_status` accepts `answered 403 Forbidden` and rejects `.403512Z` timestamps and `0.403s`.
- **A throwaway prototype of rulings 2 to 6**:
  - a holder minting on demand under a tokio mutex, renewing within 5 min of expiry and bounded to 60 s, using `jsonwebtoken` directly (scratch only);
  - `Option<&SecretString>` passed through `warm` → `Proxy::list` (sensitive header) and `Store::warm` → `refresh`;
  - `listable(status, credential)`.

  On it, the full `git_cache` suite gave **44 passed, 0 failed on three consecutive runs** (24.7 to 35.1 s).
- **Mutations of that prototype**, each caught by its own assertion:

| Mutation | Test | Failure |
|---|---|---|
| no caching: mint on every warm-up | AC1 | `the warm-ups of two mirrors minted 8 App token(s), not one held while it lasts` |
| no renewal: keep the first token | renewal | `… minted 1 token(s)` / `no warm-up fetched main's new head once the App's first token had expired` |
| App-mode refusals go down the #326 `Refused` path | AC3 | `1 warm-up(s) … refused with 401 in 30s; expected 4` |
| failed mint falls back to no credential | ruling 4 | `1 warm-up(s) … asked the App's token endpoint …; expected 4` (the credential-less 401 then skips the mirror for good) |
| token logged at debug | AC2 | `an App token, a JWT or a line of the App's key is in the log` |
| mint asks for `contents` and `metadata` | AC1 | `… minted 0 token(s); it turned requests down because: ["the body … does not ask for contents: read alone"]` |
| key-file warning removed | settings | `a key file that holds no RSA key: no warning names GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE` |
| a non-numeric App id accepted | settings | `an App id that is not a number: the App settings gave an App` |

## Harness notes

- **The settings test reruns in its own process.** My first version captured logs with a thread-scoped `tracing::subscriber::with_default`. tracing-core's `register_dispatch` drops dead dispatchers and sets `has_just_one` whenever one is live, after which callsite interest and the global max level come from whichever thread rebuilds them. With other tests running in parallel, a thread-scoped capture is therefore fragile. The test now uses `rerun()` and `Captured::start()`, as the end-to-end tests do, and slices the log per case.
- **Shared target dir.** This run's `CARGO_TARGET_DIR` stores workspace-relative dep-info, and freshness is judged by mtime. A scratch copy built in the same target dir can therefore pass as fresh for the worktree. After the scratch runs I touched the host agent's sources in the worktree and rebuilt from them; the compile RED above is from that rebuild. F starts from a clean state.
- **Run time:** each App test generates one RSA key (about 1 to 3 s in a debug build). The full `git_cache` suite took about 25 to 35 s on the prototype.

## Not pinned here, and why

- **Ruling 1's floor**: no `jsonwebtoken` in the agent, no second `app_jwt`/`InstallationToken`, no `GitHubClient` or `Config` built in the agent. It is structural; A-dup checks it at Phase 7. The tests do not care where the JWT is signed.
- **`set_sensitive(true)` on the listing's header** (ruling 3). Removing it is not caught: nothing in the stack logs header values, so it is defence in depth with no observable effect. A-dup checks it.
- **The header kept out of a URL, a credential helper or askpass** (ruling 3). This is covered by behaviour, not structure. The scan finds a token in `FETCH_HEAD` or a mirror's config, finds `credential.` in a mirror's config, and finds a token in `git-calls` (the recording `git` logs every argument).
- **The mint's 60 s bound and the one-mint-at-a-time mutex** (ruling 5). Only their effect is pinned: one mint shared by two mirrors' warm-ups. A hung token endpoint is not simulated.
- **Refusing a key file under the state directory** (finding 7's optional item, left to S).
- **The docs sweep** of "no credential" statements (finding 8) beyond the settings rows and `LoadCredential=`. S reviews it.
- **Evidence appendix:** Phase 6 duty. The facts these tests rely on in unchanged code (the #324 doubling in `warm::wait`, the failure warning's `{error:#}`, `command()` stripping `GIT_*`) get `evidence.md` entries then, if they are still outside the diff.

## Ready for F

Confirmed: the RED is valid. On the committed tree, the only failures are the three missing #327 API items. With that API stubbed, every new test fails on its own assertion, and all 37 existing tests pass. A prototype of A's rulings passes all 44 tests three times, and each pinned behaviour, once removed, fails its test. F may implement against these tests and the readings above. Do not edit a test; if one looks wrong, route it back to T.

Staged by explicit path: `crates/gridops-host-agent/tests/git_cache.rs`, `crates/gridops-host-agent/Cargo.toml`, `Cargo.lock`, this handoff, `decisions.md`.
