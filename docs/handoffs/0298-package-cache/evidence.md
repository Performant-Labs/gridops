# Evidence: #298 shared host package cache

Source facts in unchanged code that the change (F, Phase 6) relies on.

- **Fact:** A GitLab Start returns from `start` before any GitHub-only code runs, so the package-cache block added further down `start` never reaches a GitLab runner.
  **Source:** `crates/gridops-host-agent/src/docker.rs:150-153`
  **Verbatim excerpt:**
  > ```rust
  >         if prepared.target.is_gitlab() {
  >             return self
  >                 .start_gitlab(request, environment, prepared, material, start)
  >                 .await;
  > ```

- **Fact:** The image is appended to the `docker create` arguments only after the block where the package-cache arguments are added, so the cache's pairs come before the image.
  **Source:** `crates/gridops-host-agent/src/docker.rs:221`
  **Verbatim excerpt:**
  > ```rust
  >         args.extend([image.clone(), "/bin/bash".into(), "-lc".into(), script]);
  > ```

- **Fact:** Every runner container (GitHub and GitLab) the agent creates carries the label `io.gridops.fleet.environment`, which is what the check's `docker ps --filter label=…` lists.
  **Source:** `crates/gridops-host-agent/src/docker.rs:49` and `crates/gridops-host-agent/src/docker.rs:251`
  **Verbatim excerpt:**
  > ```rust
  > const LABEL: &str = "io.gridops.fleet.environment";
  > ```
  > ```rust
  >             format!("{LABEL}={environment}"),
  > ```

- **Fact:** `remove_shared_folder`, which the check calls on the moved-aside cache, first tries a plain `remove_dir`, otherwise empties the folder with a throwaway, networkless container from the given image (`find /w -mindepth 1 -delete`), then removes the folder; a failure only logs a warning.
  **Source:** `crates/gridops-host-agent/src/docker.rs:949-979`
  **Verbatim excerpt:**
  > ```rust
  > async fn remove_shared_folder(folder: &str, image: &str) {
  >     if std::fs::remove_dir(folder).is_ok() {
  >         return;
  >     }
  >     let mount = format!("{folder}:/w");
  >     let emptied = docker(&[
  >         "run",
  >         "--rm",
  >         "--pull=never",
  >         "--network",
  >         "none",
  >         ...
  >         "-c",
  >         "find /w -mindepth 1 -delete",
  >     ])
  >     .await
  >     .is_ok();
  >     if !emptied || std::fs::remove_dir(folder).is_err() {
  >         tracing::warn!("Could not remove the runner folder {folder}");
  >     }
  > }
  > ```
  (The `...` elides the unchanged `--cap-drop ALL --cap-add DAC_OVERRIDE --cap-add FOWNER --entrypoint /bin/sh -v <mount> <image>` lines 960-970.)

- **Fact:** `Refusal::configuration` answers `Configuration` not retryable, and `Refusal::runtime` answers `Runtime` retryable; the cache's Start refusal maps `NotFound`/`PermissionDenied` to the first and any other IO error to the second.
  **Source:** `crates/gridops-host-agent/src/docker.rs:990-1008`
  **Verbatim excerpt:**
  > ```rust
  >     const fn configuration(reason: String) -> Self {
  >         Self {
  >             code: FailureCode::Configuration,
  >             retryable: false,
  >             reason,
  >         }
  >     }
  >
  >     /// Docker or the disk failed; a retry may succeed.
  >     const fn runtime(reason: String) -> Self {
  >         Self {
  >             code: FailureCode::Runtime,
  >             retryable: true,
  >             reason,
  >         }
  >     }
  > ```

- **Fact:** `docker()` fails when the `docker` command exits non-zero, so a failed `docker ps` makes the check return an error (logged by the hourly loop) rather than read as "no runner running".
  **Source:** `crates/gridops-host-agent/src/docker.rs:1515-1520`
  **Verbatim excerpt:**
  > ```rust
  >     anyhow::ensure!(
  >         output.status.success(),
  >         "`docker {}` failed: {}",
  >         args.first().unwrap_or(&""),
  >         String::from_utf8_lossy(&output.stderr).trim()
  >     );
  > ```

- **Fact:** The agent runs as the unprivileged `gridops-agent` user with its state directory owned by it (mode 0700), so it can rename `package-cache` inside the state directory but cannot delete files a root job wrote under it; that is why emptying goes through the throwaway container.
  **Source:** `deploy/systemd/gridops-host-agent.service:8` and `deploy/systemd/gridops-host-agent.service:22-23`
  **Verbatim excerpt:**
  > ```
  > User=gridops-agent
  > ```
  > ```
  > StateDirectory=gridops-agent
  > StateDirectoryMode=0700
  > ```
