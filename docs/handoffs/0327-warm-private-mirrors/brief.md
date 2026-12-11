# [#327](https://github.com/Performant-Labs/gridops/issues/327) Warm private Git cache mirrors with an in-memory GitHub App token

- Title (Conventional Commit): feat(host-agent): warm private Git cache mirrors with an in-memory GitHub App token
- Closes (PR body): #327
- Rigor: in-session

The issue body follows; it is the spec. It builds on the Git cache warm-up (#323, #326), its refusal back-off (#324) and its leak scan (#321): read `crates/gridops-host-agent/src/git_cache/` (`warm.rs`, `proxy.rs`, `store.rs`) and `docs/fleet-agent.md` first.

Operator rulings (fixed; do not reopen):
- The token is a GitHub App installation token with `contents: read` only. The agent mints it from the App's key and holds it in memory only, renewing it before it expires.
- It is never written to a mirror's config, to disk, to a log, or anywhere a job container can reach: no file under the cache root, the work directories or any bind mount, and no environment variable of a job. It reaches `git` only through the warm-up's own per-command environment, the way a job's header does today.
- It is used only to warm repositories the cache already serves (fetched by a job within the warm window), never to serve a job. A job's own token still decides what the job may read.
- Without the App's settings, nothing changes: #326's behaviour and tests stay as they are.
- A 401, 403 or 404 with the token backs off as a failure and logs the status, never the token.
- The leak scan is modelled on #321's, and covers the cache root, every mirror's `config --local --list` and `remote -v`, and the captured logs: no token, no `extraheader`, no credential helper.
- Never print, log, commit or store a real token or key. Tests use generated keys and fake GitHub endpoints only.

## Problem

The Git cache's warm-up (#323, #326) uses no credential, so it warms only public repositories. When GitHub refuses a private repository's credential-less listing (401 or 404), the warm-up skips it until the agent restarts. On a host whose jobs mostly check out private repositories, the warm-up therefore does almost nothing: on one host, 7 of the 8 repositories its cache serves are private. Each cold mirror then costs the next job up to the request limit (60 s) before it is passed through.

## Design

- **Credential:** a GitHub App installation token with `contents: read` only, minted by the agent from the App's key and held only in memory. It is renewed before it expires.
- **Never stored:** the token is never written to a mirror's config, to disk, or anywhere a job container can reach (no file under the cache root, the work directories or any bind mount, no environment variable passed to a job). It is passed to the warm-up's own requests the way a job's header is today: through the `git` environment for one command.
- **Scope:** it is used only for warm-ups of repositories the cache already serves, those a job has fetched within the warm window. It is never used to serve a job: a job's own token still decides what the job may read, as the authorization check does now.
- **Optional:** without the App's settings the warm-up behaves as today (public repositories only). The settings and the key's source are documented; the key is read from a root-only path outside every job mount.
- **Refusals:** a 401, 403 or 404 with the token backs off as a failure (#324's rule for 403) and logs the status, never the token.

## Acceptance

- A warm-up of a private repository that a job used within the window fetches the tips it lacks, using the App token.
- A leak scan like #321's: after warm-ups with the token, no file under the cache root, no mirror's `config --local --list` or `remote -v`, and no log line contains the token, an `extraheader` or a credential helper.
- A 401, 403 or 404 to a warm-up with the token backs off and retries, and leaks nothing.
- With no App settings, the behaviour and the tests of #326 are unchanged.

