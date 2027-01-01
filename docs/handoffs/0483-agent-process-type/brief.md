# Brief: #483, the Tart agent is installed as a background process, so macOS slows it and no macOS runner starts

Rigor: in-session. Test first. The story has no UI surface.

- Title (Conventional Commit): fix(deploy): the Tart agent is not a background process, and its missing answer is named

## The story

Read #483 with its comments first. On a Mac whose Tart agent was installed from `deploy/launchd/dev.gridops.tart-agent.plist`, no macOS runner started any more: the pool said "The runner host has no safe capacity available" although no VM ran. The template sets `ProcessType` to `Background`, macOS then gives the agent little CPU and slow disk access, its health check (it runs `ps -axww -o user=,args=` and three more commands) went over the manager's `TART_AGENT_READ_TIMEOUT` of 5 s, and the manager took the agent for not answering. With `ProcessType` set to `Standard` and the agent restarted, both waiting runners started within half a minute.

## Scope of this story

The issue's "What to change" has four points. **This story builds points 1 and 4** and the "Done when" boxes that belong to them:

1. **Template and documents (point 1).**
   - `deploy/launchd/dev.gridops.tart-agent.plist` no longer uses `Background`. Use `Standard`, the value the issue proved; if the plan review finds a better documented value, say why in `decisions.md`.
   - `deploy/launchd/dev.gridops.host-agent.plist` has the same setting: check it and decide, with the reason written down (the agent that `scripts/install.sh` installs already uses `Interactive`).
   - Check the installer `scripts/install-tart-agent.sh` and its shell test `scripts/test-install-tart-agent.sh`: a **new installation** must not run the Tart agent as a background process, and a test shows it.
   - **Existing installations keep the old value.** The documents (`docs/macos-runners.md`, `docs/fleet-agent.md`, `docs/fleet-automation.md`, and the CHANGELOG entry the project's rules ask for) or the installer say how to change it: the exact steps to change the key and restart the agent, and how to tell which value an installation has. Write them as steps a person can follow on a Mac, without assuming anything that was not checked.
2. **Event text (point 4).** When the manager took the agent for not answering in time, the pool's event says that, **with the time limit**, instead of "The runner host has no safe capacity available" (`crates/gridops-reconciler/src/main.rs`, the "Runner provisioning waiting" event; the manager's read timeout and the outage handling are in `crates/gridops-manager/src/main.rs` and `tart_outage_tests.rs`). Find where a timed-out agent read becomes that event and carry its reason through by the existing way the pool's reason and event metadata are passed; no second channel. A test shows that a slow agent leads to an event that names the missing answer and the limit, not capacity. The tests for a sleeping Mac still pass, unchanged in what they check.

**Not in this story, to be named in the report as not built:** point 2 (the slot check reads less of every process, or keeps its answer for a moment) and point 3 (the manager allows a longer answer time). Do not build them, and do not change `TART_AGENT_READ_TIMEOUT` or the reconciler's waiting rule (#122).

**What only a real Mac can prove, to be named in the report as not proven:** that `Standard` (or the chosen value) really makes the agent's health check quick, that launchd applies the changed key after the documented restart, and that `ps` shows other users' `tart run` processes. Nothing runs on a Mac: the work is done on a Linux machine with file checks, script tests and Rust tests only.

## Keep away from

Another story (#505) changes `crates/gridops-api/src/fleet/mod.rs`, the health files (`crates/gridops-api/src/fleet/health*.rs` and their tests) and the token form. Do not edit them. If the change seems to need one, stop and say so in `decisions.md` instead.

## This is a public repository

Write neutral words only, in the code, tests, documents, commit messages, the brief and the handoffs: no names of machines, people or addresses (no host names, user names, IP addresses, home folders). A token or key in a test is made up and starts with `test-`, `dummy-` or `example-` and is plain words after it. Nothing goes live from this story: no call to a live server that changes anything, no real token, no change of a setting on a server.

## Rules for every stage (the machine and the repository)

- **Long suites:** two at once while the machine's 1-minute load is under 22, none from 26; start them at least 2 minutes apart. No full local suites (`cargo test --workspace`, the whole JS suite): CI runs those. Run the tests of the crates and files you changed, one crate at a time, at low priority (`nice -n 15`).
- **Scratch:** a probe, test output, a log or a screenshot goes only into the stage's own temp dir, which the stage empties at its end. Never a copy of the repository, a log or a probe in the session scratchpad, in the worktree, in a home folder or a literal `/tmp`. A probe or sample file holds no line that looks like an assignment to a token, key, password or secret.
- **RM rule:** never `rm` with `$(...)`, a variable or a glob. Name each file or folder by its fixed full path.
- **Processes:** never end a process by name or pattern (no `pkill`, `killall`, `kill` of a found list): only a process whose number you got when you started it.
- **Environment:** never print an environment (`env`, `printenv`, `set`, `export -p`); print names only.
- Hooks stay on: no `--no-verify`. Never commit `PUSH-HELD.txt`, `.prompt.txt` or `.usage.json`.
- **Pushes:** one push per review round. Every finding of a review is fixed or answered in writing in a comment on the pull request. The pull request is not merged by the run: `mergeMode` is `manual`.
- The pull request body says `Refs #483` (points 2 and 3 are not built), what changed, what is not proven, and which checks ran.
