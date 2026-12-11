# Handoff-S: Phase 8 - Per-machine Git cache for ephemeral runners (#297)

**Date:** 2026-12-09
**Branch:** feat/297-git-cache (audited head 784b03d; the last source change is F's 7d8cdd2, and the commits after it add handoffs only)
**Issue:** #297
**Handoff-T reviewed:** docs/handoffs/0297-git-cache/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0297-git-cache/handoff-A.md (up-front plan, PASS) and handoff-A-dup.md (anti-duplication gate, PASS)
**Handoff-F reviewed:** docs/handoffs/0297-git-cache/handoff-F.md
**Spec:** the issue body as copied into docs/handoffs/0297-git-cache/brief.md (the brief states it is the spec)
**Operator-facing report:** N/A (no visual surface)

## A precondition
Confirmed. `handoff-A.md` is PASS (0 block, 8 warn) and `handoff-A-dup.md` is PASS (0 block, 3 warn). F honoured A's warns: the `with_git_cache` seam, `--mount ...,readonly`, reqwest upstream with hyper inbound only, an explicit aws-lc-rs provider, secret handling, the amended "never accepts inbound" statements, and the module layout. I found no quality finding that conflicts with A's verdict.

## T precondition
Confirmed. `handoff-T-green.md` reports zero blocking issues. Its one oddity is a timing failure of `gridops-api ... concurrent_misses_on_every_window_share_one_live_reading` in the first full workspace run. I confirmed `git diff decc23d -- crates/gridops-api` is empty, so this diff does not touch that crate. T re-ran it alone (3 of 3 passed) and the full workspace again (no failure).

## Visual-diff-tool precondition (visual / web projects only)
N/A. This is a Rust host-agent feature with no rendered surface, so the browser and visual-diff preconditions do not apply. No HTML report is required.

## Visual diff results (visual / web projects only)
N/A.

## Preview / spec sanity check
The issue is the source of truth. I checked it against the conventions that apply (API contracts, security, secrets, the crate's own documented rules) and found no defect that justifies ADVISORY-HOLD.
- The proxy contract is coherent. `CONNECT github.com:443` only, `info/refs` and `ls-refs` always go upstream, and the job's own header is the only credential.
- The design's one gap is not a contradiction. The brief does not say which process hosts the listener when the privileged helper split is used. A flagged it, and F implemented A's reading.

## Independent confirmation on the audited head
I did not redo Tier 1/2. I ran one cheap confirmation through the run's build env and process guard, so a PASS does not rest only on earlier reports:
`cargo test -p gridops-host-agent --locked --test git_cache --test docker_runtime --test docker_gitlab`
- git_cache: 7 passed
- docker_runtime: 3 passed
- docker_gitlab: 11 passed

## Spec compliance
I read every module of `git_cache/` (`mod`, `tls`, `protocol`, `proxy`, `store`, `maintenance`), the `docker.rs` / `main.rs` / `lib.rs` / Cargo / CHANGELOG diffs and the `fleet-agent.md` diff against the issue text.

**Design: how runners reach it**
| Requirement | Compliant | Where / notes |
|---|---|---|
| Opt-in via `GRIDOPS_AGENT_GIT_CACHE_LISTEN`; unset = off, nothing changes | YES | `main.rs` `start_git_cache()` returns `None` when unset; `DockerRuntime::new` is unchanged and `git_cache` is `None`. |
| Runner gets `GIT_CONFIG_COUNT=2`, `KEY_n`, `VALUE_n` with `http.https://github.com/.proxy = http://<listen>` and `.sslCAInfo = /etc/gridops-git-cache/ca.pem`, scoped to github.com URLs | YES | `Handle::runner_args()`, `mod.rs:144`; pinned by the AC1/AC2 test. |
| Only `CONNECT github.com:443` is accepted; any other target is refused | YES | `mod.rs connect()`: a non-CONNECT gets 405, a wrong host or port gets 403. F's probe showed a refused tunnel to `example.com:443`. |
| TLS ends with a `github.com` leaf signed by a per-machine CA in the state dir; the CA key is 0600 and agent-only; only the CA certificate is mounted, read-only | YES | `tls.rs`: the key is opened with mode 0600 (never briefly world-readable), `ca.pem` is 0644 in a 0700 directory, and the leaf lives in memory only. The mount is `--mount type=bind,source=<root>/ca.pem,target=...,readonly`, which is the form A required. |
| The cache authenticates with the job's own `Authorization`; no credential is stored; the header is held in memory only, reaches the child only through its environment, and is never logged | YES | `HeaderValue` marked sensitive or `SecretString`. The header reaches `git fetch` via `GIT_CONFIG_*` env only. The `authorized` map stores SHA-256 digests. No log line carries the header or a URL with credentials, and `error.without_url()` is used. AC6 test is green. |

**Design: what the cache serves, and fallback**
| Requirement | Compliant | Where / notes |
|---|---|---|
| `info/refs` and `ls-refs` always go to GitHub | YES | `protocol::servable` accepts only `command=fetch`; GET `info/refs` goes through `pass_through`. The stale-refs test proves it. |
| Serve only protocol v2 `fetch` with `deepen 1`, no filter, no `deepen-since/-not/-relative`, no `want-ref`, once every want is in the mirror | YES (stricter) | Implemented as an allow-list of capabilities and arguments, so anything unknown passes through. This is stricter than the brief's deny-list and safe. |
| Check the request's own `Authorization` with GitHub before serving; relay 401/403/404 as is; remember a positive for 5 minutes keyed by SHA-256(header, repository) | YES | `proxy.rs authorize()`, `AUTHORIZED_FOR = 5 min`, `key()`. A refusal keeps GitHub's status, `WWW-Authenticate`, `Content-Type` and body. See the note on the observed check below. |
| A missing want waits for one refresh per repository; concurrent jobs share it; refresh is `git fetch --depth=1 --no-tags <url>.git +<sha>:refs/gridops/want/<sha>` with the requesting job's header | YES | `store.rs ready()` / `refresh()`: `refresh` mutex plus a re-check after acquiring it. The refresh runs in its own task, so waiters still get it if the first job disconnects. `--quiet` is the only extra flag. |
| Anything else, a still-missing want, or a failed refresh passes through unchanged; a stale or empty cache gives GitHub's result | YES | `from_mirror` returns `None` and the route falls to `pass_through`; an upload-pack with no output also passes through. |
| Everything not a git upload-pack call (LFS, `receive-pack`, other github.com paths) passes through unchanged | YES | `upload_pack()` requires POST, `Git-Protocol: version=2` and the upload-pack content type. Everything else streams through reqwest with hop-by-hop headers stripped and no redirect followed. |

**Design: the mirrors and maintenance**
| Requirement | Compliant | Where / notes |
|---|---|---|
| One bare shallow mirror per repository at `<state>/git-cache/mirrors/github.com/<owner>/<repo>.git`, `gc.auto=0`, `uploadpack.allowAnySHA1InWant=true`; names validated, no `..` | YES | `mirror_path` is the only path builder. It checks the character set, length, `.`, `..` and a leading `-`. `create()` writes the config and renames a staging directory into place atomically. |
| Serving runs the mirror's own `git upload-pack --stateless-rpc` with `GIT_PROTOCOL=version=2` | YES | `store::upload_pack`. The child is shielded from `GIT_*` env and from system and global config. |
| Mirrors are not mounted into containers; checkouts are self-contained | YES | Only the CA file is mounted. No alternates anywhere. |
| Hourly maintenance: drop want refs not served for 7 days, `git gc --prune=now` under the exclusive lock, evict least-recently-used whole mirrors over `GRIDOPS_AGENT_GIT_CACHE_MAX_GB` (default 20); no credentialed periodic fetch | YES, with one documented deviation | `maintenance.rs`. The exclusive lock is the `access` RwLock, so serving and refreshing wait. gc runs only on mirrors that a refresh or a dropped ref changed since the last pass. F documented this in handoff-F and in `fleet-agent.md`. It does not change observable behaviour, since an unchanged mirror has nothing to prune. I accept it. |
| Failure: configured into a runner only when the listener is up; upstream errors reach the client as without the cache; a restart brings the listener back on the same address | YES | `Handle::is_up()` (the accept loop clears the flag when it ends, and the CA file must exist) gates `docker.rs`. An unreachable GitHub gives a 502 from the proxy, which is what git sees from a failed proxy. The address is read from the same setting at start. |

**Work list**
| Item | Compliant | Notes |
|---|---|---|
| `git_cache/` module with CA and leaf, CONNECT listener, routing, v2 parsing, authorization check and cache, mirror store with per-repo locking and refresh, upload-pack serving, maintenance | YES | One file per component. |
| `docker.rs`: GitHub runner containers only | YES | The addition is after the GitLab early return in `start`. GitLab and native runners are unchanged. A GitLab guard test is green. |
| `main.rs`: start the cache when the setting is set | YES | Only in `serve`'s in-process branch. With `GRIDOPS_AGENT_HELPER_SOCKET` set it logs a warning and does not start. A bad address or failed start is logged and the agent runs without it. |
| Cargo: hyper, hyper-util, http-body-util, rustls, tokio-rustls, rcgen | YES, plus `flate2` | `flate2` was added to gunzip request bodies over 1 KiB (a persistent runner's `have` list). It is already in the lock, pure Rust, workspace-declared, and F justified it. `rustls` is used through `tokio_rustls::rustls`. |
| `docs/fleet-agent.md`: Git cache section and settings table | YES | Section covers what it does, the setting, the systemd drop-in, what is cached and what passes through, security, disk use and upkeep. Two settings rows, the state-dir row, the intro and the helper-socket row are updated. The CHANGELOG entry is also there (A warn 7). |

**Acceptance criteria**
| AC | Result | Evidence |
|---|---|---|
| 1. Setting unset leaves `docker create` unchanged | MET | The extended `a_runner_container_is_created_with_the_flags_its_image_needs` forbids `GIT_CONFIG` and `gridops-git-cache`. The new docker_runtime test compares plain and cached arguments and requires them equal after removing only the cache's own pairs. |
| 2. Four `GIT_CONFIG_*` values (plus the count) and a read-only CA-certificate mount only; never the key, never a mirror | MET | Same test: exact `--mount` string, exact key/value pairs, `ca.pem` has no private key and is 0644, every file under the root that holds a key is 0600 and named in no argument, and no argument names `mirrors`. |
| 3. End-to-end with real git: right tree; repeat makes no upstream upload-pack call; stale cache; upstream 401 relayed; no `deepen 1` passes through | MET | Four e2e tests, green here. |
| 4. Concurrent fetches of one missing SHA cause exactly one refresh | MET | The test uses six jobs and a 2 s upstream delay. T's mutation (a refresh mutex per job) fails it with "6 concurrent fetches caused 5 refreshes". |
| 5. Names outside GitHub's character set, or with `..`, refused | MET | The unit test over about 19 refused names and 4 accepted ones. |
| 6. No token in a log line, a child's arguments or a file | MET | The e2e test captures TRACE logs, every recorded git argv and every file under the root across a refresh, a served fetch, a 401 and a pass-through. It requires a recorded refresh so the argv check is not vacuous. T's mutation (auth skipped) also fails it. |
| 7. clippy `-D warnings` and workspace tests pass | MET | CI's exact clippy command and `cargo test --workspace --locked` ran clean for F and for T. The one flaky `gridops-api` timing test is in an untouched crate (see the T precondition). |
| 8. `docs/fleet-agent.md` documents the feature and the setting | MET | See the work-list row. |

**On the "observed" authorization check (F's deviation).** The brief has the proxy make a `GET info/refs?service=git-upload-pack` with the request's `Authorization` before serving. F also treats GitHub's 2xx to git's own passed-through `info/refs` call, which carries the same header for the same repository, as that positive answer. That is the same question asked of GitHub with the same credential, so it saves a round trip (about 160 ms on the lossy host) and does not weaken the guarantee:
- the answer is keyed by header and repository, so one repository's yes never covers another or another header;
- an explicit check is still made whenever no fresh yes is on record, which the direct-POST test exercises;
- the check still runs before any refresh;
- a missing, differing or revoked header never matches a recorded key.

I accept it as compliant.

## Quality audit
| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | The proxy relays GitHub's statuses and relevant headers for refusals, uses 405 and 403 for non-CONNECT and wrong-target tunnels, 413 for an oversized servable-class body and 502 for an unreachable upstream. Pass-through strips hop-by-hop headers and does not follow redirects or decompress. |
| Error handling | PASS | Every failure of the cache path (auth unknown, refresh failure, upload-pack with no output, undecodable or unknown body) falls back to GitHub. Start failures are logged and never end `serve`. Accept errors back off rather than spin. 502 and failed-refresh paths are not tested (advisory 1). |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A: PASS plan review and PASS anti-duplication gate. Layers touched: host-agent crate only. No change to `gridops-core`, `HelperRequest`, the journal or the protocol. |
| Code organization | PASS | A module per concern. No `unwrap`, `expect`, `allow(`, `unsafe`, `TODO` or `println!` in `git_cache/`, checked by grep. Dead code would have failed clippy. Locks are acquired in a safe order. A reader never waits on the refresh mutex while holding `access`, and the refresh task holds both only until it returns, so maintenance's exclusive lock cannot deadlock a refresh or a serve. |
| Security | PASS | See "Security" below. |
| Performance | PASS | The pack is streamed through a channel, with `upload-pack` killed if the client leaves. Pass-through is streamed. Only upload-pack bodies are buffered (cap 64 MiB; gunzip cap 64 MiB). Per fetch the cache costs one `git cat-file --batch-check` and one `upload-pack`. The auth map is pruned at 4096 entries. |
| Visual regression | N/A | Not a visual project. |
| Naming consistency | PASS | `GRIDOPS_AGENT_GIT_CACHE_*` follows the `GRIDOPS_AGENT_*` pattern. Test names say the behaviour, as the crate's neighbours do. |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

**Security (the part this feature exists to get right).**
- *Job cannot read a repository its token cannot read.* The check runs before any serve or refresh and is keyed by header and repository. A job whose token is refused never causes a fetch into a mirror. The READER-on-`acme/secret` case catches a key that uses the header alone, and the REVOKED case catches a missing check. T's mutation (skip the check) fails two tests.
- *No cross-repository or cross-job access.* Mirrors are never mounted, and the only mounted file is the CA certificate. A job reads a mirror only through a request that GitHub has just cleared for that repository.
- *Not an open proxy.* The upstream is a fixed base URL joined to the request's path, and the `Host` header is dropped. An absolute-form request cannot change the target. Only `CONNECT github.com:443` is accepted. The docs tell operators never to bind `0.0.0.0`.
- *Credential handling.* The header never goes to disk or to argv, and never into a log field. `Authorization` on outbound requests is marked sensitive. A child sees it only through its own environment, with `GIT_TRACE*` and `GIT_CURL_VERBOSE` stripped by removing every inherited `GIT_*` variable.
- *CA.* The key is created 0600, never readable by others even briefly, and stays under a 0700 directory. The CA is path-length constrained to 0. The leaf is regenerated on each start and held in memory.
- *Path traversal.* `mirror_path` is the only builder; the path and `.git` handling in `Mirror::of` cannot produce `..` or an empty name.

**Test quality (rubric §7).** 7 tests in `tests/git_cache.rs` (6 e2e, 1 unit), 1 new test and 1 extended test in `tests/docker_runtime.rs`, 1 guard in `tests/docker_gitlab.rs`.
- *Names one behaviour and fails for the right reason:* yes, for all of them. T's mutations show that removing the auth check fails exactly the auth and secrecy tests, and removing refresh serialization fails exactly the AC4 test. The pass-through-only stub in T-red failed every e2e test on its own feature assertion.
- *Tier-correct and non-duplicative:* the AC5 case is a unit test on a pure function. AC1 and AC2 are integration tests on `docker create` arguments with a stand-in `docker`. The e2e tier (real `git`, real TLS, `git http-backend`) is used only where AC3, AC4 and AC6 require it. The two refresh-filling tests (`a_shallow_fetch...` and `a_commit_pushed...`) overlap on the cold-fill path, but each adds a distinct assertion (the repeat makes no upstream call; `ls-remote` is fresh and a newer commit is fetched). I do not call that duplication.
- *Behavioural, not structural:* assertions are on trees fetched, upstream requests seen, statuses, files and the arguments git was run with, not on internals. The argv assertion in the AC6 test reads the recording `git` on PATH, which is behaviour (what the cache executed), not structure.
- *Proportionate:* nine tests for a new network-facing module with eight acceptance criteria. No fan-out tests and no snapshot or padding smells. No "delete or merge" finding.
- *Minor:* `files_under` is copied into both `tests/docker_runtime.rs` and `tests/git_cache.rs` (different test binaries, a small helper). I do not flag it as a finding.

## Scope check
F delivered the brief's Work list and AC1-AC8 and nothing beyond it.
- **Over-delivery:** none material. `flate2` is the one dependency beyond the brief's list, justified and already in the lock. `host_runtime_with` and `Config::with_max_bytes` are needed seams.
- **Under-delivery:** none. The rollout step (deploy to the lossy host, set the drop-in, measure) is explicitly outside the story and needs the operator's OK. F did not do it, and rightly.
- **Lockfile:** F's own lock change is one line (`flate2` in the agent's dependency list). The 13 new packages in the branch's lock diff (`rcgen` and its `x509-parser` / `asn1-rs` / `der-parser` / `nom` tree, `yasna`) entered with T-red's test dependencies and are rcgen's own tree, which the brief anticipated. No existing version moved. aws-lc-rs is not bumped, because `rcgen` is pinned at 0.14.9 on purpose. I did not build the musl release target here, and the build is inferred from the same aws-lc-rs that reqwest already builds.

## Verdict

PASS — all eight acceptance criteria are met, the implementation matches the issue's design (including every security property it states), the quality is acceptable, and nothing is out of scope. Ready for O to commit.

## Advisory notes
None blocks the commit. They are for the diff gate and for follow-up issues if the operator agrees.
1. **Untested paths.** T and F both named them: the gzip request path, the 5-minute TTL, hourly maintenance and LRU eviction, the `main.rs` wiring (serve-only, the helper-socket warning), the `is_up` gate, and a `filter` or `deepen-since` pass-through. The gzip path is the one to watch in production, because it covers persistent runners whose history makes the request over 1 KiB. It fails safe: a decode failure passes the request through. A pure-function test of `decoded` and of `protocol::servable`'s refusals (A warn 8 suggested these) would be cheap. Also untested: the 502 and failed-refresh paths.
2. **A job-level `env: GIT_CONFIG_COUNT` bypasses the cache.** A workflow step that sets its own `GIT_CONFIG_COUNT` replaces the runner's, so that step's git goes straight to GitHub. It is not broken, but `fleet-agent.md` does not say so.
3. **`0.0.0.0` is refused only in the docs.** `GRIDOPS_AGENT_GIT_CACHE_LISTEN=0.0.0.0:7878` is accepted by the code and would give runners an unreachable proxy address. A start-up warning or refusal would match the docs' "never".
4. **No connection cap and no idle timeout inside a tunnel.** The listener is meant to be bound to a bridge address, so this is local-only. Worth hardening if the address is ever shared more widely.
5. **A staging directory from a crash is never swept.** `.creating-<uuid>` directories (the atomic mirror creation) left by a crash are not counted by `size()` or removed.
6. **The 7-day clock restarts with the agent.** Last-served times are in memory, so a want ref with no record counts as served at agent start. The size limit still bounds disk use, and LRU uses the on-disk marker's mtime, which survives restarts.
7. **The 60-minute refresh timeout** can still be hit by a first fetch of a very large repository over a saturated uplink (the lossy-host case: about 270 MB at about 57 KB/s). Those jobs pass through as today and the mirror fills when the uplink is quieter. Worth measuring in the rollout.
8. **Rollout reminder.** Measure an aftersight checkout before and after, and confirm that `linux-host-i` runners (and any profile with its own Docker network) can reach the listen address, before raising the cap.
9. **Flaky unrelated test.** `gridops-api` `concurrent_misses_on_every_window_share_one_live_reading` failed once under full-workspace load and passes alone. It is not caused by this change, and an issue is worth filing if it recurs in CI.
