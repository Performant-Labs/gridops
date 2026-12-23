# Decision journal: #401

## T (Phase 4, RED) — 2026-12-22T18:20:48-07:00
- **Decided:** Nine integration tests with real git and sockets, neutral between a relay and a probe. The configuration method is `Config::with_connect_bound`. The default is measured (10 to 15 s) on a real hung connection, not read from a constant. When every connection hangs, the job is passed to GitHub at the request limit, not sooner. The bound covers the whole TLS handshake, so a handshake that stops halfway has its own test.
- **Assumed:** No plan or `handoff-A.md` exists at this rigor; the brief is the only source. `2 connection attempts` is an acceptable log wording.
- **Hedged:** The connect test is Linux only (it reads `/proc/net/tcp` and relies on a full accept queue dropping SYNs). Relay isolation, `NO_PROXY` and the docs are left to Phase 6. The host measurement needs a deployment.
- **Evidence:** `cargo test -p gridops-host-agent --test git_cache`: 56 passed, 9 failed, each on its own assertion. The same nine passed on a throwaway scratch prototype, as did the 56.

## F (Phase 6) — 2026-12-22
- **Decided:** A probe on git's own HTTP trace, not a relay: git keeps its proxy, CA and TLS handling. Bound 10 s. A hung
  `git fetch` is killed with its process group and started again at once, for up to 300 s per attempt, without using up the
  retry waits. The proxy's and the App's requests get three connections, and only a failure to connect is retried.
- **Assumed:** git's trace says `=> Send header: <request line>` only once the connection is set up, in the host's git as in
  the 2.53.0 used here.
- **Hedged:** A git that traces nothing is never cut. The trace is dropped line by line and reaches no log.
- **Evidence:** `cargo test -p gridops-host-agent --test git_cache`: 65 passed, 0 failed; the 13 git cache unit tests passed;
  `evidence.md`.

## T (Phase 7, GREEN) — 2026-12-22T18:59:29-07:00
- **Decided:** PASS. Added tests for a later connection of one `git fetch` and for a pushed body whose connection hangs,
  and an assertion that the given-up fetch's helper lets go of the hung connection. Removed the `ConnectBound` trait.
- **Assumed:** The 14 `gridops-manager` failures under the leak check are this machine's socket path length: the crate is
  untouched and passes 117 of 117 with the run's `TMPDIR` alone.
- **Hedged:** git 2.43 untried; the host measurement needs a deployment; the leak check did not cover the three packages
  run without it.
- **Evidence:** `git_cache` 67 passed; Clippy with CI's flags clean; three mutations each failed their own test.

## R (Phase 8, combined review) — 2026-12-22T19:03:42-07:00
- **Decided:** PASS, four warnings and no blocking finding. F extended the existing objects; no parallel path.
- **Assumed:** T-green's test and Clippy results hold at 830bd8a; they were not rerun.
- **Hedged:** git 2.43 untried; the host measurement needs a deployment, so the pull request should use Refs unless the operator says otherwise.
- **Evidence:** read the diff from 872975e; one `git ls-remote` against github.com over HTTP/2 showed a request line the reader accepts and no line without the trace prefix; `handoff-R.md`.
