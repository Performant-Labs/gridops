# Decision journal: #401

## T (Phase 4, RED) — 2026-12-22T18:20:48-07:00
- **Decided:** Nine integration tests with real git and sockets, neutral between a relay and a probe. The configuration method is `Config::with_connect_bound`. The default is measured (10 to 15 s) on a real hung connection, not read from a constant. When every connection hangs, the job is passed to GitHub at the request limit, not sooner. The bound covers the whole TLS handshake, so a handshake that stops halfway has its own test.
- **Assumed:** No plan or `handoff-A.md` exists at this rigor; the brief is the only source. `2 connection attempts` is an acceptable log wording.
- **Hedged:** The connect test is Linux only (it reads `/proc/net/tcp` and relies on a full accept queue dropping SYNs). Relay isolation, `NO_PROXY` and the docs are left to Phase 6. The host measurement needs a deployment.
- **Evidence:** `cargo test -p gridops-host-agent --test git_cache`: 56 passed, 9 failed, each on its own assertion. The same nine passed on a throwaway scratch prototype, as did the 56.
