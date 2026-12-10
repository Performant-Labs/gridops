# Evidence: #304 Playwright browser cache

## F (Phase 6)

- **Fact:** Cleanup's `inspect` of a runner answers the image on the first line, then one mount source per line. `playwright_folder_before_rm` skips the first line and looks for the runner's folder among the rest.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1348-1357`
  **Verbatim excerpt:**
  > async fn container_mounts(id: &str) -> Option<String> {
  >     docker(&[
  >         "inspect",
  >         "-f",
  >         "{{.Config.Image}}{{\"\\n\"}}{{range .Mounts}}{{.Source}}{{\"\\n\"}}{{end}}",
  >         id,
  >     ])
  >     .await
  >     .ok()
  > }

- **Fact:** Cleanup removes the runner's Playwright folder through the existing shared-folder removal, which `parse_shared_folders_leftover_in` now also gets the Playwright runners root for. That removal deletes an empty folder directly; otherwise a throwaway container of the runner's image empties it (a root job's files are not the agent's to delete), and then the folder is removed.
  **Source:** `crates/gridops-host-agent/src/docker.rs:1410-1439`
  **Verbatim excerpt:**
  > async fn remove_shared_folder(folder: &str, image: &str) {
  >     if std::fs::remove_dir(folder).is_ok() {
  >         return;
  >     }
  >     let mount = format!("{folder}:/w");
  > ...
  >         "find /w -mindepth 1 -delete",
  >     ])
  >     .await
  >     .is_ok();
  >     if !emptied || std::fs::remove_dir(folder).is_err() {
  >         tracing::warn!("Could not remove the runner folder {folder}");
  >     }
