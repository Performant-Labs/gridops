# Evidence: #297 Git cache

Source facts in **unchanged** code that the diff or T's tests rely on.

- **Fact:** A GitLab Start returns from `DockerRuntime::start` before the GitHub-only code where the cache's `runner_args()` are added, so GitLab runners never get the cache.
  **Source:** `crates/gridops-host-agent/src/docker.rs:157-161`
  **Verbatim excerpt:**
  > ```
  >         if prepared.target.is_gitlab() {
  >             return self
  >                 .start_gitlab(request, environment, prepared, material, start)
  >                 .await;
  >         }
  > ```

- **Fact:** The crate's rule for read-only bind mounts is `--mount …,readonly` rather than `-v`, because `-v` makes the daemon create a missing source. `Handle::runner_args` follows it for the CA certificate.
  **Source:** `crates/gridops-host-agent/src/docker.rs:951-953`
  **Verbatim excerpt:**
  > ```
  > /// and the runner root, each at its own path; the image's externals cache read-only at its own
  > /// path, with `--mount` because `-v` would make the daemon create a missing source; the variables
  > /// that tell the runner script where each is; and the tool cache in the work folder, so `/__t` is
  > ```

- **Fact:** The production systemd unit runs `run` in-process (it sets no `GRIDOPS_AGENT_HELPER_SOCKET`), and its state directory is mode 0700. So the cache, which starts only beside an in-process runtime, is available in the shipped deployment, and its root sits under a 0700 directory.
  **Source:** `deploy/systemd/gridops-host-agent.service:12-23`
  **Verbatim excerpt:**
  > ```
  > Environment=GRIDOPS_AGENT_STATE_DIR=/var/lib/gridops-agent
  > Environment=RUST_LOG=gridops_host_agent=info
  > # Uncomment to let profiles that need Docker-in-job run here. Without it the
  > # agent reports the Docker socket as unsupported and GridOps queues those
  > # placements as capability_unverified. The machine's grant in GridOps must
  > # also allow the Docker socket.
  > #Environment=GRIDOPS_AGENT_DOCKER_SOCKET=/var/run/docker.sock
  > ExecStart=/usr/local/bin/gridops-host-agent run
  > Restart=always
  > RestartSec=10
  > StateDirectory=gridops-agent
  > StateDirectoryMode=0700
  > ```
