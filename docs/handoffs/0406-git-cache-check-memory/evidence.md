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
