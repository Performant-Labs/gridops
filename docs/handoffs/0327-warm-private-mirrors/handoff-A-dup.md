# Handoff-A-dup: Phase 7 - Warm private Git cache mirrors with an in-memory GitHub App token  (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** feat/327-warm-private-mirrors
**Diff base:** 1fe1ba6   **Diff head:** c5e6694
**Reuse map:** none (no `survey.md`); the floor is the one set in `handoff-A.md` rulings 1 to 5
**Verdict:** PASS

## Summary

F extended the objects the plan review named and built no parallel path. The warm-up still uses the one listing (`Proxy::list`), the one fetch (`Store::warm` → `refresh(…, By::Warm)` → `fetch`'s env-only `http.extraheader`) and the one refusal classifier path (`listable`). The App token is minted by a Config-free function added to `gridops_core::github`, so the host agent has no second JWT signer. All five floor checks hold. Two warns follow.

## Floor checks (`handoff-A.md` rulings 1 to 5)

| Ruling | Check | Result |
|---|---|---|
| 1 | No `jsonwebtoken` in the agent's `Cargo.toml`; no second `app_jwt`, `AppClaims`, `InstallationToken` or API-version constant in the agent; no `GitHubClient` or core `Config` built there | Holds. The agent's `Cargo.toml` gains only dev-dependencies (`chrono`, `rsa`, for the tests). `app.rs` calls `gridops_core::github::mint_installation_token` and `check_app_key`. `api_request` was factored out of `GitHubClient::api_request` and is shared, so the headers and API version are not copied. |
| 2 | Holder given only to `warm::run`; `Proxy::list` and `Store::warm` take the credential as a parameter; no `*_with_token` copies; no `remember` from the warm-up | Holds. `start` builds `app::Token` and passes it to `warm::run` alone. It is not a field of `Store`, `Proxy`, `Serving` or `Handle`. `list` and `warm` each gain an `Option<&SecretString>`. `list` never calls `remember`. |
| 3 | Header only through the existing `fetch` env path and a sensitive reqwest header; no URL, helper or askpass | Holds. `list` marks the header `set_sensitive(true)`. `store.rs` changes only doc comments and the parameter, and `refresh` passes the header to the unchanged `fetch`. The core mint maps errors through `without_url()`. |
| 4 | One classifier; no retry without the token in App mode | Holds, with warn 1. A failed mint ends the warm-up as `Outcome::Failed`, and no listing without the token follows. `warm.rs` gains no classifier. The no-App path is `listable` unchanged. |
| 5 | On-demand renewal, one mint at a time, bounded, explicit `contents: read` | Holds. The `tokio::sync::Mutex` is held across the mint. `RENEW_BEFORE` is 5 min, as in core. `MINT_TIMEOUT` is 60 s. The body is `{"permissions":{"contents":"read"}}`. |

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/git_cache/proxy.rs` (`listable_with`, after `listable`) | `listable_with(status, credentialed)` is a second function around `listable`, where ruling 4 said `listable` should be told whether a credential was sent. It only delegates to `listable`, so there is one set of refusal rules, and `listable_tests` is untouched. It is still two entry points for one decision. | Optional. Fold the `credentialed` flag into `listable` (the one existing caller gains an argument), or leave it and keep any later change to the rules in `listable`. |
| 2 | warn | `crates/gridops-core/src/github.rs` (`mint_installation_token`, beside `installation_token_with_credentials` and `scoped_installation_token`) | The core now has three code paths that POST to `/app/installations/{id}/access_tokens`, parse `InstallationToken` and parse `expires_at`. Ruling 1 made routing the two existing ones through the new function optional, and F did not. The agent has no duplicate, so this is no block. It is a small duplication inside the shared crate. | Follow-up, not this story: route `scoped_installation_token` (and the cached variant) through `mint_installation_token`. |

No architectural drift was found in the rework. Layering, dependency direction (agent → core, no reverse), naming (`app.rs`, one noun, as `proxy`, `store` and `warm`), the settings (`GRIDOPS_AGENT_GIT_CACHE_APP_*`, read in `main.rs` and checked by a helper that warns and returns `None`, as `seconds_setting` does) and `Config` builders (`with_app`, and `with_app_api` marked as for tests, as `with_upstream` is) all follow the neighbouring code.

## Notes for F

None. This is a PASS.
