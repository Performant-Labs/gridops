# Evidence: source facts the change relies on

- **Fact:** the Git cache runs in the same process as the dispatcher, so one in-memory record of starts serves both.
  **Source:** `crates/gridops-host-agent/src/main.rs:377-379`
  **Verbatim excerpt:**
  > /// The Git cache when `GRIDOPS_AGENT_GIT_CACHE_LISTEN` is set (#297). It runs
  > /// only in `run`'s own process, beside the runtime it serves: with a separate
  > /// helper (`GRIDOPS_AGENT_HELPER_SOCKET`) the runtime can't see it. A cache
- **Fact:** the runner root, where the peak file is, is removed only after the work folder's use is logged.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1852-1854`
  **Verbatim excerpt:**
  >                     if let Some((image, folders)) = leftover {
  >                         remove_shared_folders(&folders, &image).await;
  >                     }
- **Fact:** the runner's script ends with the runner's own status and errexit off, which an `EXIT` trap does not change.
  **Source:** `crates/gridops-core/src/provisioning.rs:367-368`
  **Verbatim excerpt:**
  > set +e
  > exit "$runner_status""#
- **Fact:** `tree::touch`, which writes both markers, makes an empty file or only sets its time.
  **Source:** `crates/gridops-host-agent/src/tree.rs:128-135`
  **Verbatim excerpt:**
  > /// Creates `path` if it is missing and sets its mtime to now.
  > pub(crate) fn touch(path: &Path) -> io::Result<()> {
  >     fs::OpenOptions::new()
  >         .create(true)
  >         .append(true)
  >         .open(path)?
  >         .set_modified(SystemTime::now())
  > }
- **Fact:** a want ref never served by this process counts as served when the store was made, so a test ages `Store::started` to
  make a want ref stale.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1566-1571`
  **Verbatim excerpt:**
  >     pub(super) fn last_served(&self, path: &Path, sha: &str) -> Instant {
  >         lock(&self.served)
  >             .get(path)
  >             .and_then(|served| served.get(sha).copied())
  >             .unwrap_or(self.started)
  >     }
- **Fact:** a warm-up into an empty mirror fetches at depth 1, so the test mirrors are shallow.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:1318`
  **Verbatim excerpt:**
  >             (State::Empty | State::Shallow, false) => (Some("--depth=1"), "at depth 1"),
- **Fact:** a warm-up starts a history check only on a whole mirror, so none runs beside a test's shallow one.
  **Source:** `crates/gridops-host-agent/src/git_cache/store.rs:871-875`
  **Verbatim excerpt:**
  >         // A whole mirror is checked now, so the next job's history fetch
  >         // finds it verified rather than wait for the check (#385).
  >         if !shallow(&mirror.path) {
  >             self.check_soon(mirror);
  >         }
- **Fact:** the proxy lets a job read when GitHub answers its `info/refs` with success, which the fetch test's stand-in does.
  **Source:** `crates/gridops-host-agent/src/git_cache/proxy.rs:368-373`
  **Verbatim excerpt:**
  >         if status.is_success() {
  >             // A few hundred bytes; read so the connection is reused.
  >             let _ = response.bytes().await;
  >             self.remember(key);
  >             return Authorization::Allowed;
  >         }
- **Fact:** the end figure is read from the last line of `df -Pk` (total, then used), which the stand-in `docker` prints.
  **Source:** `crates/gridops-host-agent/src/docker/work_in_memory.rs:903-908`
  **Verbatim excerpt:**
  > fn used_and_size(df: &str) -> Option<(u64, u64)> {
  >     let mut fields = df.lines().last()?.split_whitespace().skip(1);
  >     let size = fields.next()?.parse().ok()?;
  >     let used = fields.next()?.parse().ok()?;
  >     Some((used, size))
  > }
- **Fact:** the script test's "before #418" text copies the shared runner's setup part, which this change does not edit.
  **Source:** `crates/gridops-host-agent/src/docker.rs:2481-2495`
  **Verbatim excerpt:**
  > const SHARED_RUNNER_ROOT_SETUP: &str = r#"gridops_image_dir=$PWD
  > for gridops_entry in "$gridops_image_dir"/* "$gridops_image_dir"/.[!.]* "$gridops_image_dir"/..?*; do
  >   [ -e "$gridops_entry" ] || [ -L "$gridops_entry" ] || continue
  >   [ "${gridops_entry##*/}" = externals ] && continue
  >   cp -a "$gridops_entry" "$GRIDOPS_RUNNER_ROOT/"
  > done
  > ln -sfn "$GRIDOPS_RUNNER_EXTERNALS" "$GRIDOPS_RUNNER_ROOT/externals"
  > gridops_env=$GRIDOPS_RUNNER_ROOT/.env
  > if [ -f "$gridops_env" ]; then
  >   grep -v -e '^RUNNER_TOOL_CACHE=' -e '^AGENT_TOOLSDIRECTORY=' "$gridops_env" > "$gridops_env.gridops" || true
  >   mv "$gridops_env.gridops" "$gridops_env"
  > fi
  > printf 'RUNNER_TOOL_CACHE=%s\nAGENT_TOOLSDIRECTORY=%s\n' "$RUNNER_TOOL_CACHE" "$RUNNER_TOOL_CACHE" >> "$gridops_env"
  > cd "$GRIDOPS_RUNNER_ROOT"
  > "#;
