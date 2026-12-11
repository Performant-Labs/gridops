# Handoff-S: Phase 8 - Warm private Git cache mirrors with an in-memory GitHub App token (#327)

**Date:** 2026-12-11
**Branch:** feat/327-warm-private-mirrors (HEAD 4201db1; production code last changed in F's commit d0fc723)
**Issue:** #327
**Brief (spec):** docs/handoffs/0327-warm-private-mirrors/brief.md (issue #327 and the operator rulings)
**Handoff-T reviewed:** docs/handoffs/0327-warm-private-mirrors/handoff-T-green.md (and handoff-T-red.md for the RED record)
**Handoff-A reviewed:** docs/handoffs/0327-warm-private-mirrors/handoff-A.md (plan review) and handoff-A-dup.md (anti-duplication gate)
**Handoff-F reviewed:** docs/handoffs/0327-warm-private-mirrors/handoff-F.md
**Operator-facing report:** N/A (no visual surface; see below)

## A precondition

Confirmed. `handoff-A.md` is PASS (8 warn findings, six of them rulings, no block). `handoff-A-dup.md` is PASS (all five floor checks hold; two warns).

## T precondition

Confirmed. `handoff-T-green.md` reports "Blocking issues: None". `git diff d0fc723..HEAD` outside `docs/handoffs` is empty, so the code T verified is the code audited here.

## Visual-diff-tool precondition

N/A. The change is a Rust host-agent module, a function in `gridops-core`, settings and Markdown docs. No page, screen, wireframe or CSS is touched, so there is no Tier 3 visual diff and no operator HTML report. The browser-tool and visual-diff preconditions apply to visual / web projects only.

## Preview / spec sanity check

No defect in the source of truth. Points weighed:

- The brief asks for the key to be read "from a root-only path outside every job mount", while the agent runs as `gridops-agent` on Linux. A root-only file would be unreadable to it. A resolved this in plan review (finding 7) with systemd `LoadCredential=`, and the docs carry it. The spec is implementable as written.
- Native jobs run as the agent's user and can read whatever the agent reads. The operator's rulings cover job containers; the docs state the native-trust caveat. Not a spec defect.
- The 401, 403, 404 rule and #324's backoff do not conflict with each other.

No ADVISORY-HOLD.

## Visual diff results

N/A (no visual surface).

## Spec compliance

Each row is the brief's acceptance, design or operator-ruling text, checked against the diff `1fe1ba6..HEAD` (production code read in full: `app.rs`, the `github.rs` addition, and the changes to `warm.rs`, `proxy.rs`, `store.rs`, `mod.rs`, `main.rs`).

| # | Requirement | Where it is met | Compliant |
|---|---|---|---|
| AC1 | A warm-up of a private repository a job used within the window fetches the tips it lacks, using the App token | `warm::warm` gets the header first, then `Proxy::list(.., credential)` and `Store::warm(.., credential)` → `refresh(.., By::Warm)` → `fetch`'s `http.extraheader`. The warmed set is still `job_uses()` within the window. Test `a_private_repository_a_job_used_is_warmed_with_the_app_token` (tests/git_cache.rs:4383) asserts every cache-own request for both private repositories carried an App token, and that the mirrors gained the new commits | YES |
| AC2 | Leak scan like #321's: no file under the cache root, no mirror `config --local --list` or `remote -v`, no log line holds the token, an `extraheader` or a credential helper | `nothing_leaked` scans every settled file under the test's directory (cache root, checkouts and `git-calls` included), each mirror's config and remotes, the runner arguments and the captured log, for the token (raw and as the header's base64), the JWTs and the key's PEM lines; it also rejects `credential.` / `extraheader` in config, runner args and logs. Test at :4428, and again at the end of the AC3 test | YES |
| AC3 | 401, 403 or 404 to a warm-up with the token backs off, retries, leaks nothing | `listable_with(status, credentialed)` (proxy.rs:499) turns any non-success into `Unlisted::Failed("GitHub answered {status} to the App's token")`, so `Refused` (skip until restart) is never produced with the App; `end` backs the mirror off by #324's doubling and warns naming the repository and status. Test at :4452 runs the three statuses, checks the gap after the third refusal is at least three intervals, that the warning names the repository and the status, that a new commit is fetched once GitHub takes the token again, and then runs the leak scan | YES |
| AC4 | With no App settings, #326's behaviour and tests are unchanged | `Config::new` sets `app: None`; `start` passes `None` to `warm::run`; `list` and `warm` get `None` and behave as before; `listable_with(_, false)` is `listable`. The diff of `tests/git_cache.rs` removes only 25 stand-in lines (credential parsing and fixture construction, refactored to carry the App) and no assertion of an existing test; the 37 existing tests, `a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once` and `listable_tests` pass without edit (T-green) | YES |
| R1 | Token is an App installation token with `contents: read` only, minted by the agent from the App's key, held in memory, renewed before it expires | `Token::header` (app.rs:178) mints `{"permissions":{"contents":"read"}}` explicitly on every mint through `gridops_core::github::mint_installation_token`; held in a `Mutex<Option<(SecretString, Instant)>>`; renewed on demand when less than 5 minutes remain; one mint at a time; 60 s bound. Test `the_app_token_is_renewed_before_it_expires` (:4531) and the body check in the stand-in's token endpoint | YES |
| R2 | Never written to a mirror's config, disk, log, or anywhere a job container can reach: no file under cache root / work directories / bind mount, no job environment variable | The token exists only in `Token`'s mutex and in the header `SecretString` of a warm-up task. `Store::fetch` puts it in the `GIT_CONFIG_*` environment of that one `git` child (unchanged path; `command()` strips inherited `GIT_*`). It never reaches the URL (`FETCH_HEAD`), an argument, `credential.helper`, `GIT_ASKPASS` or `git config`. The reqwest header is `set_sensitive(true)` (proxy.rs:327). Log lines carry the App id and installation id only. No `Debug` on `App` or `Token`. Mint errors go through `without_url()`; `check_app_key` drops the parser's error; a key read error shows its `ErrorKind` only | YES |
| R3 | Reaches `git` only through the warm-up's own per-command environment, as a job's header does | Same `fetch` path, no second fetch function. Evidence in `evidence.md` | YES |
| R4 | Used only to warm repositories the cache already serves; never to serve a job; a job's own token still decides | `start` hands `Option<Arc<Token>>` to `warm::run` and nothing else; it is not a field of `Store`, `Proxy`, `Serving` or `Handle`. `Proxy::list` never calls `remember`. The AC1 test also asserts that READER (whose token cannot read `acme/secret`) still gets GitHub's 404 for a commit the App's token warmed | YES |
| R5 | Without the App's settings nothing changes | See AC4; `app_settings` is silent when none is set (test :4658 pins no log line) | YES |
| R6 | 401, 403 or 404 with the token backs off as a failure and logs the status, never the token | See AC3. A failed mint is `Outcome::Failed` before any listing, so no request goes to GitHub without the token (test :4587) | YES |
| R7 | Settings and the key's source documented; key read from a root-only path outside every job mount | `docs/fleet-agent.md`: three Settings rows; a "Warm private repositories with a GitHub App" section (App creation, root-owned 0400 source, `LoadCredential=` with `%d`, macOS, all-or-nothing warnings, one-installation note, native-trust caveat); warm-up bullet, log lines and Security updated. Test :4784 pins the rows and `LoadCredential=` | YES |
| R8 | Never print, log, commit or store a real token or key; tests use generated keys and fake GitHub endpoints | Keys are generated per test (`app_key`, RSA 2048, `rsa` as a dev-dependency); the token endpoint is the stand-in's `/api/app/installations/{id}/access_tokens`. A grep of the diff (outside the handoffs) for `ghs_`, `ghp_`, PEM headers and base64 key bodies finds only the stand-in's generated `ghs_0327AppToken` prefix and the settings test's fake `ghs_0327NotAKey…` string | YES |
| Dup | A ruling 1: reuse core's minter; no second JWT signer in the agent | `mint_installation_token` and `check_app_key` added to `gridops_core::github`, reusing `app_jwt`, `InstallationToken`, `API_VERSION` and the headers (via the shared free `api_request`). `grep` finds no `app_jwt`, `jsonwebtoken`, `AppClaims`, `InstallationToken` or `API_VERSION` in `crates/gridops-host-agent` | YES |
| Naming | Settings and names follow neighbours | `GRIDOPS_AGENT_GIT_CACHE_APP_ID`, `…_APP_INSTALLATION_ID`, `…_APP_KEY_FILE`; `app.rs`, `Config::with_app`, `with_app_api` (test-only note, as `with_upstream`) | YES |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No endpoint changed. The outbound mint matches GitHub's: `POST /app/installations/{id}/access_tokens`, Bearer JWT (RS256, `iat` -60 s, `exp` +9 min, `iss` the App id), `Accept` and `X-GitHub-Api-Version`, a User-Agent, body `{"permissions":{"contents":"read"}}`; the git header is `Basic base64("x-access-token:<token>")`, the form `actions/checkout` sends |
| Error handling | PASS | A failed mint, a timed-out mint, a refusal of the token (401/403/404), an unreadable or non-RSA key, a partial or non-numeric setting: each is a named warning or a backed-off failure, none stops the agent or skips a mirror until restart |
| UI/UX match to spec | N/A | No UI |
| Accessibility | N/A | No UI |
| Architecture gate | PASS | A: PASS (plan) and PASS (anti-duplication). No quality finding below conflicts with either verdict |
| Code organization | PASS | One new noun-named private module (`app.rs`, as `proxy`, `store`, `warm`); the existing listing, fetch and classifier extended rather than copied; docs of every changed statement updated (A finding 8). No dead code, `TODO`, `dbg!`, `println!`, `#[allow]`, `unwrap` or `unsafe` in the diff |
| Security | PASS | See R2. Key read once at start into a `SecretString`; `App`/`Token` have no `Debug`; header sensitive; the mint's non-success body (first 500 chars of GitHub's reply) can reach a warning, and GitHub's error bodies do not echo credentials. The key file's location is documented but not enforced (advisory 1) |
| Performance | PASS | On-demand mint: one token is shared by every mirror's warm-up for about 55 minutes with GitHub's 1 h tokens. All outbound calls bounded (60 s mint, existing listing and fetch bounds). Failures back off per mirror |
| Visual regression | N/A | No visual surface; the project's suite is Rust |
| Naming consistency | PASS | See the Naming row above |
| Test quality (`testing/test-quality.md` §7) | PASS | See below |

### Test-quality audit (§7)

Seven new tests in `crates/gridops-host-agent/tests/git_cache.rs`, for a feature story with five acceptance behaviours: proportionate. No "delete or merge" finding.

- **:4383 AC1** names one scenario (a warm-up of private mirrors with the App). Its three assertions (token on every own request, one shared mint, a job's own token still decides) share one expensive e2e setup and each fails for its own reason. Cheapest sufficient tier: the behaviour is the interplay of timer, listing, real `git fetch` and mint, so e2e is right.
- **:4428 AC2** is the leak scan. It asserts the absence of the token, JWT and key lines in places, not an implementation detail. Fails if the token reached a file, config, runner argument or log (T-green's mutation and T-red's prototype mutations showed this: a logged token was caught).
- **:4452 AC3** loops 401, 403 and 404. This is not a fan-out re-proving one branch: before this change the classifier treated 401/404 (skip until restart) and 403 (back off) differently, so each status is a distinct way the new rule could regress. The backoff-gap check and the warning-names-the-status check are distinct from AC1's.
- **:4531 renewal** pins "never past `expires_at`, at least one renewal", not the 5-minute margin (behaviour, not implementation).
- **:4587 failed mint** pins "backs off and no request goes without the token", which AC3 does not cover (a refusal is not a mint failure).
- **:4658 settings** and **:4784 docs** sit at the cheapest tier (no server). The docs test follows the existing settings-docs test's precedent. No tautological, unreachable-outcome, mock-shaped, snapshot or coverage-padding test found.
- T-green's mutation (the listing sent no credential) failed 5 of the 7. `set_sensitive`, the 60 s bound and the mint mutex are not pinned by a test; F and T both said so; I read them in the code (proxy.rs:327, app.rs:45, app.rs:178) and they are present. Not asserting them is acceptable: nothing logs header values, and a hung endpoint is not worth a 60 s test.
- Existing tests are untouched; the stand-in's refactor removed only its credential-parsing and fixture-building lines.

## Scope check

Delivered what the brief and A's plan fixed, no more:

- Core: one new `pub` function, one type and `check_app_key`, plus the shared `api_request` factored out of the client (a refactor-to-extend named by A ruling 1). `GitHubClient`'s own two mint methods are not routed through the new function (A made it optional; the manager's paths and their faked tests stay untouched).
- Host agent: `app.rs`, `Config::with_app`/`with_app_api`, the credential parameter on `Proxy::list` and `Store::warm`, the three settings in `main.rs`, and doc and log-text updates (A finding 8).
- Docs: Settings rows, warm-up, logs, Security, the new section.
- F's file count (8 production files plus docs) is over the ~6-file guide; F weighed it and kept the single feature whole, and A's plan fixed the file set. Two files are doc or wiring lines. Accepted.
- Under-delivery: none against the acceptance criteria. The two optional items F skipped (a commented `LoadCredential` example in the systemd unit; refusing a key under the state directory) are advisory below.
- One wording change touches the no-App path: the refusal info line now ends "a GitHub App's settings would let the warm-up read it" instead of "the cache holds no token to warm it with". A finding 8 listed that text for update, the behaviour is the same, and the unchanged #326 test passes.

## Verdict

PASS — all acceptance criteria and operator rulings are met, the implementation is spec-compliant, quality is acceptable, and no quality finding conflicts with A. Ready for O to commit (PR body: `Closes #327`).

## Advisory notes

Non-blocking, for the PR body or follow-ups:

1. **The key file's location is documented, not enforced.** `app.rs`'s module doc says the key is read "from a file outside the state directory", but the code reads whatever path it is given. A finding 7 left a guard to S as optional. It is not in the acceptance criteria, so it is not a gate item. A cheap follow-up: warn when the path is under the agent's state directory, or is group- or world-readable.
2. **Native trust.** On a machine granted native trust, a native job runs as the agent's user and can read the key. The docs say not to configure the App there. Worth a line in the PR body.
3. **A hung token endpoint serialises warm-ups.** The mutex is held across the mint, so with N mirrors due and a hanging API, warm-ups queue for up to 60 s each. Each mirror backs off afterwards, so the cost is bounded; no change needed.
4. **Renewal test timing.** `the_app_token_is_renewed_before_it_expires` uses a real 5 s token (the stand-in truncates `expires_at` to the second, so about 4 to 5 s of life) and fails if any request carries an expired token. On a very loaded CI host, a warm-up (listing plus fetch) over about 4 s could fail it. It ran green in every run F and T made. Watch it; if it flakes, lengthen `SHORT_TOKEN` and the sleep together.
5. **A-dup's two warns carry over.** `listable_with` wraps `listable` (two entry points for one decision, one set of rules); and `gridops-core` now has three POSTs to `access_tokens`. Follow-up, not this story: fold the flag into `listable`, and route `scoped_installation_token` and the cached variant through `mint_installation_token`.
6. **CHANGELOG.** Release sections are written in the version-bump PR (#323 and #326 did not touch it). The Unreleased #297 entry says the cache "stores no credential", which stays true. The bump PR should mention the optional App settings.
7. **Systemd unit.** The optional commented `LoadCredential` example was not added; the docs carry the drop-in.
8. **Docs cosmetics.** One reflowed Security bullet in `docs/fleet-agent.md` (the line beginning `job with that header and nothing else.`) is longer than its neighbours.
