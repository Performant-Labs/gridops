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
  **Source:** `crates/gridops-host-agent/src/tree.rs:99-106`
  **Verbatim excerpt:**
  > /// Creates `path` if it is missing and sets its mtime to now.
  > pub(crate) fn touch(path: &Path) -> io::Result<()> {
  >     fs::OpenOptions::new()
  >         .create(true)
  >         .append(true)
  >         .open(path)?
  >         .set_modified(SystemTime::now())
  > }
