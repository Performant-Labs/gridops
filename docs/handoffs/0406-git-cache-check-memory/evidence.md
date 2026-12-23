# Evidence: #406 check a mirror's history in memory

Source facts in unchanged code that the change relies on.

## F

- **Fact:** Every `git` the cache runs is killed when its future is dropped, so a cancelled check's `index-pack` stops writing before its directory is removed.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:2140`
  **Verbatim excerpt:**
  > ```
  >     command.stdin(Stdio::null()).kill_on_drop(true);
  > ```

- **Fact:** Any failure `check` returns marks the mirror broken, which starts a rebuild. So a check that ran out of memory must not return one.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1648-1653`
  **Verbatim excerpt:**
  > ```
  >         Some(Err(failure)) => {
  >             verification.broken = true;
  >             tracing::warn!(
  >                 "Git cache: verifying {} failed ({failure}); passing its history fetches to GitHub and rebuilding its mirror",
  >                 mirror.name()
  >             );
  > ```

- **Fact:** A runner that shares the Docker socket is given the socket, its work folder, its runner root and the externals cache, and nothing under `/dev/shm`.
  **Source:** `crates/gridops-host-agent/src/docker.rs:2266-2270`
  **Verbatim excerpt:**
  > ```
  >         format!("{work}:{work}"),
  >         "-v".into(),
  >         format!("{root}:{root}"),
  >         "--mount".into(),
  >         format!("type=bind,source={externals},target={externals},readonly"),
  > ```

- **Fact:** The shipped unit runs as its own user and its last settings are these; none is a memory limit, and `PrivateTmp` covers `/tmp` and `/var/tmp` only.
  **Source:** `deploy/systemd/gridops-host-agent.service:22-26`
  **Verbatim excerpt:**
  > ```
  > StateDirectory=gridops-agent
  > StateDirectoryMode=0700
  > NoNewPrivileges=true
  > ProtectSystem=full
  > PrivateTmp=true
  > ```
- **Fact:** The shared work folder is under the agent's state directory, not on `/dev/shm`.
  **Source:** `crates/gridops-core/src/fleet/work_folder.rs:34`
  **Verbatim excerpt:**
  > ```
  > pub const SHARED_WORK_ROOT: &str = "/var/lib/gridops-agent/work";
  > ```

## T (Phase 6)

- **Fact:** A rebuild logs `rebuilding the mirror`; the tests' `troubles` reads that line to prove none began.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1117-1121`
  **Verbatim excerpt:**
  > ```
  >         tracing::info!(
  >             "Git cache: rebuilding the mirror of {} with the whole history of {} wanted object(s)",
  >             mirror.name(),
  >             wants.len()
  >         );
  > ```

- **Fact:** A fetch sent to GitHub in place of the mirror logs `passed a fetch`; `troubles` reads that too.
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:610-614`
  **Verbatim excerpt:**
  > ```
  >                     tracing::warn!(
  >                         "Git cache: passed a fetch of {} to GitHub ({why}): {}{tried}",
  >                         parts.uri.path(),
  >                         response.status()
  >                     );
  > ```

- **Fact:** The cache's root exists before the check's memory takes its canonical path for the copies' name prefix, so a restarted agent finds the same prefix.
  **Source:** `crates/gridops-host-agent/src/git_cache/mod.rs:490-491`
  **Verbatim excerpt:**
  > ```
  >     private_dir(&config.root)?;
  >     let acceptor = tls::acceptor(&config.root)?;
  > ```

## F, fix round on PR #416

- **Fact:** Each of the two steps of one check may take half an hour, so a check that runs in memory and then on disk may take four.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:102-104`
  **Verbatim excerpt:**
  > ```
  > /// The longest each step of a mirror's check may take: making the pack of
  > /// its whole history and reading it back, then checking that copy.
  > const CHECK_TIMEOUT: Duration = Duration::from_mins(30);
  > ```

- **Fact:** With no listen address the agent never calls `git_cache::start`, so nothing removes a leftover copy.
  **Source:** `crates/gridops-host-agent/src/main.rs:381`
  **Verbatim excerpt:**
  > ```
  >     let listen = env::var("GRIDOPS_AGENT_GIT_CACHE_LISTEN").ok()?;
  > ```
