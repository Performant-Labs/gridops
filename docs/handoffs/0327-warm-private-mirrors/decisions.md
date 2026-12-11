# Decision journal: #327 Warm private Git cache mirrors with an in-memory GitHub App token

## Phase 3 Architecture (A, up-front plan review) - 2026-12-11T09:52:43+00:00
- **Decided:** PASS: no block findings, 8 warn findings, 6 of them rulings (docs/handoffs/0327-warm-private-mirrors/handoff-A.md).
  - (1) Minting reuses `gridops_core::github`. One Config-free `pub` function there mints an installation token with `app_jwt`, the existing headers and `InstallationToken`. Routing `GitHubClient`'s two mint methods through it is optional. The agent gets no `jsonwebtoken` dependency, no second JWT signer, and no `GitHubClient` or `Config`.
  - (2) A private `git_cache` module owns the token holder, which is passed only to `warm::run` and is never a field of `Store`, `Proxy`, `Serving` or `Handle`. `Proxy::list` and `Store::warm` take an `Option<&SecretString>` parameter, the whole `Authorization` value. The warmed set stays `job_uses()`. The warm-up never calls `remember`.
  - (3) The header reaches `git` only through `fetch`'s existing `http.extraheader` environment path, and reaches the listing as a sensitive reqwest header. Its form is `Basic base64("x-access-token:<token>")`. It never goes into a URL (`FETCH_HEAD`), a credential helper, askpass or arguments.
  - (4) `listable` stays the one classifier: with a credential, every non-success is `Failed` and names the status. App mode is decided at start. With the App, the warm-up never takes the `Refused` path, and a failed mint is a backed-off failure, never a retry without the token. Without the App, #326 and #324 are unchanged.
  - (5) Renewal is on demand, 5 min before expiry (core's margin), one mint at a time under a tokio mutex, each mint bounded. Every mint asks for `contents: read` explicitly. One installation is named by a setting; several installations are a follow-up.
  - (6) The settings are `GRIDOPS_AGENT_GIT_CACHE_APP_*`, and the key is given as a file path. A helper modelled on `seconds_setting` parses them: none set means silent, partial or invalid means a warning, then the cache runs without the App. They reach the cache through `Config::with_app`. The API URL has a const default and a test override, and trusts `upstream_ca`.
  - (7) Key delivery on Linux is systemd `LoadCredential=` with `%d/<name>`, because the agent runs as `gridops-agent`. The docs carry the caveat about native trust.
  - (8) A documentation and comment sweep of every "no credential" statement.
- **Assumed:**
  - With no `survey.md`, the brief, the code it names and the `gridops-core` minter found here serve as the Reuse map.
  - The brief's spec text is issue #327 as the brief quotes it. It was not compared with the live issue.
  - GitHub's git HTTP accepts an installation token as `Basic base64("x-access-token:<token>")`, the form `actions/checkout` uses. This was not checked against GitHub.
- **Hedged:**
  - Ruling 1 lets F choose whether `GitHubClient`'s existing mint methods are routed through the new function. Routing them would touch manager paths whose tests fake `access_tokens` (`gridops-api/tests/control_plane_contracts.rs:588`, `gridops-reconciler/src/start_tests.rs:444`).
  - Finding 7, native trust: a native job runs as the agent's user, so it can read the key. This is documented as a caveat; the operator ruling about storage is not reopened. Whether the agent refuses a key under the state directory is left to S.
  - A single installation means repositories outside it back off for good, up to the 30-minute cap, and log a warning on each attempt.
- **Evidence:**
  - Read in full: `git_cache/warm.rs`, `git_cache/mod.rs` and `git_cache/proxy.rs`.
  - Read in part: `git_cache/store.rs` (`Store`, `warm`, `refresh`, `fetch`, `command`, `git`), `gridops-core/src/github.rs` (client, the mint methods, `app_jwt`), `gridops-core/src/config.rs` (`from_env`), `gridops-host-agent/src/main.rs` (module doc, `start_git_cache`), `deploy/systemd/gridops-host-agent.service`, and `docs/fleet-agent.md` (Settings, Git cache warm-up, logs, Security, Run as a service).
  - Read in tests: `tests/git_cache.rs` (module doc, `credential()`, the #321 scans, the #324 refusal test, the fixture's `with_upstream`).
  - Searched for: `jsonwebtoken`, `app_jwt`, `EncodingKey` and `access_tokens` across the crates; the callers of `Proxy::list` and `Store::warm`; the `rsa` dev-dependency precedent in `gridops-api` and `gridops-reconciler`.
  - Format precedent: `docs/handoffs/0331-cleanup-by-placement/handoff-A.md` (PASS with rulings).

## Phase 4 Tests RED (T) - 2026-12-11
- **Decided:** RED valid (docs/handoffs/0327-warm-private-mirrors/handoff-T-red.md). 7 new tests in `crates/gridops-host-agent/tests/git_cache.rs`: 5 e2e (AC1 warm-up with the App token, plus one shared mint and the scope check; AC2 leak scan; AC3 401/403/404 back off and retry; renewal; failed mint backs off with no credential-less fallback) and 2 unit (the settings helper; the docs).
  - Contract pinned, following A's example names: `git_cache::app_settings(app_id, installation_id, key_file: Option<&str>) -> Option<App>` (sync), `Config::with_app(App)`, `Config::with_app_api(base_url)`, and the settings `GRIDOPS_AGENT_GIT_CACHE_APP_ID`, `…_APP_INSTALLATION_ID` and `…_APP_KEY_FILE`.
  - Mint checks follow GitHub's: a User-Agent; an RS256 JWT with the App's `iss` and `exp` at most 10 min away; a body whose `permissions` is exactly `{"contents":"read"}`. Header form: `Basic base64(x-access-token:<token>)`.
  - Test-only dev-dependencies: `chrono` and `rsa 0.9` (`getrandom`). No `jsonwebtoken` in the agent's manifest. `Cargo.lock` gains two dependency edges and no new packages.
  - The settings test reruns in its own process, because a thread-scoped tracing subscriber is unreliable while other tests run in parallel (tracing-core's `has_just_one`).
- **Assumed:**
  - Blank settings are not pinned either way; only unset is pinned as silent.
  - The App id and installation id are whole numbers, as GitHub's are.
  - "Renewed before it expires" is pinned as never using a token past its `expires_at`, plus at least one renewal, rather than as A's 5-minute margin itself. Any margin passes.
  - Exactly one mint for two mirrors over several warm-ups with a 1 h token reads "held only in memory", together with ruling 5's shared mint.
- **Hedged:**
  - Not pinned: ruling 1's floor and `set_sensitive(true)` (structural; A-dup at Phase 7), the mint's 60 s bound (no hung endpoint simulated), and refusing a key under the state directory (finding 7, for S). A mutation removing `set_sensitive` passes, because nothing logs header values.
  - The AC3 warning check matches the status as a standalone number after the log line's timestamp, so a timestamp such as `.403Z` cannot satisfy it.
- **Evidence:**
  - Compile RED on the worktree: `cargo test -p gridops-host-agent --locked --test git_cache --no-run` gives only E0425 `app_settings` ×2 and E0599 `with_app`.
  - Behavioural RED on a stubbed scratch copy: 37 passed, 7 failed, each on its own assertion; clippy (all targets) and rustfmt clean.
  - GREEN path: a probe of the stand-in's controls passed, including a JWT signed by `jsonwebtoken` as core's `app_jwt` signs one. A throwaway prototype of rulings 2 to 6 gave 44/44 on three runs.
  - 8 prototype mutations were each caught: no caching, no renewal, the Refused path, the no-credential fallback, a logged token, extra permissions, a silent key warning, a lenient id.
  - Scratch was under `/tmp` and has been removed. The worktree's sources were touched and rebuilt, because the run's shared target dir uses workspace-relative dep-info and judges freshness by mtime.

## Phase 6 Implementation (F) - 2026-12-11
- **Decided:** GREEN (docs/handoffs/0327-warm-private-mirrors/handoff-F.md): `git_cache` suite 44/44 on two runs, lib 38/38, core tests green, workspace clippy and rustfmt clean.
  - Ruling 1: one Config-free `gridops_core::github::mint_installation_token` (plus `check_app_key`, `MintedToken`), built on the existing `app_jwt`, `InstallationToken` and the API headers, which moved into a free `api_request` that `GitHubClient::api_request` now calls. `GitHubClient`'s own mint methods are not routed through it (optional; left alone so the manager's paths do not change).
  - Ruling 2: new private `git_cache/app.rs` with `App`, `app_settings` and the holder `Token`. `start` gives `Option<Arc<Token>>` to `warm::run` only. `Proxy::list` and `Store::warm` take `Option<&SecretString>`; no new listing or fetch function; the listing never calls `remember`.
  - Ruling 3: the header is `Basic base64(x-access-token:<token>)`, built inside `Token`. The listing sets it as a sensitive reqwest header; the fetch uses the existing `http.extraheader` env path.
  - Ruling 4: `listable` is unchanged so `listable_tests` stay as they are. `listable_with(status, credentialed)` is a thin wrapper: when a credential was sent, any non-success becomes `Failed` naming the status; without one it is `listable`. A failed mint is `Outcome::Failed`, with no listing.
  - Ruling 5: on demand, renewed when less than 5 minutes are left, under a `tokio::sync::Mutex` held across the mint, bounded to 60 s, always asking for `{"permissions":{"contents":"read"}}`.
  - Ruling 6: settings `GRIDOPS_AGENT_GIT_CACHE_APP_ID`, `…_APP_INSTALLATION_ID` and `…_APP_KEY_FILE`, read in `main.rs` through `app_settings`. `Config::with_app` and `Config::with_app_api` (default `https://api.github.com`). The mint client trusts `upstream_ca`.
- **Assumed:**
  - Blank settings count as unset (as `seconds_setting` treats them), so three blank settings are silent.
  - Ids must parse as `u64`, and the installation id must also fit `i64` (core's type).
  - The key check signs a throwaway JWT with core's `app_jwt`, so a PEM that wraps junk is refused at start, not at the first mint.
- **Hedged:**
  - The scope cap (more than ~6 files) was weighed and not applied. It is one feature whose single test suite cannot be split without leaving tests RED, and A's plan fixed the files. 8 production files plus docs.
  - `maintenance.rs` had a doc-comment edit ("with no credential" dropped). A's finding 8 did not list it, but the statement became false with the App.
  - No commented `LoadCredential` example was added to the systemd unit (finding 8, optional). The docs carry the drop-in instead.
- **Evidence:** the outputs are in the handoff's Tier 1 section. The facts in unchanged code are in `evidence.md`.

## Phase 7 Verify GREEN (T) - 2026-12-11
- **Decided:** PASS. The suite T authored is GREEN with no edit (git_cache 44/44, lib 38/38, workspace tests, clippy and rustfmt clean). No blocking Tier 2 issue; U is N/A (no UI).
- **Assumed:** F's unpinned items (60 s mint bound, mint mutex, sensitive header) are verified by reading and left to A-dup.
- **Hedged:** none.
- **Evidence:** a temporary mutation (the listing sent no credential) failed 5 of the 7 new tests and was reverted; no `jsonwebtoken` or second `app_jwt` in the host agent. Details in handoff-T-green.md.

## Phase 7 Anti-duplication gate (A) - 2026-12-11
- **Decided:** PASS. F extended the named objects (`Proxy::list`, `Store::warm`, `fetch`'s env path, `listable`) and minted through one Config-free function in `gridops_core::github`. No second JWT signer in the agent, and the holder goes to `warm::run` only.
- **Assumed:** none.
- **Hedged:** two warns, neither a block: `listable_with` wraps `listable` (ruling 4 said to tell `listable` itself), and core now has three POSTs to `access_tokens` because routing the two existing ones through the new function was optional.
- **Evidence:** handoff-A-dup.md floor-check table, from the diff 1fe1ba6..c5e6694.
