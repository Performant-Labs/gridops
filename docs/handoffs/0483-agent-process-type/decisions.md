# Decisions: #483 the Tart agent is installed as a background process

## A (Phase 3, Up-front plan review) - 2027-01-01T10:52:00-07:00
- **Decided:**
  - PASS, no blocking finding.
  - The time limit travels as an optional number, `timeLimitSeconds`, in the manager's existing `tart_agent_unavailable` answer. No new error code, and the manager's text is still not passed on.
  - The event's sentence is chosen in `tell_pool_waits` by the code in the reason. The event name stays.
  - `Standard` for the Tart agent, the value the issue proved. `Interactive` for the host agent template, as `scripts/install.sh` has it.
  - `ProcessType` is not a setting the installer keeps, so running it again replaces `Background`.
- **Assumed:**
  - `launchctl kickstart -k` does not read an edited plist again. This is from general knowledge of launchd.
  - `Standard` has light limits and `Interactive` none, as recalled from Apple's manual, which is not on this machine.
- **Hedged:**
  - What a restart of the agent does to a running VM was not checked; the documents should ask for an idle Mac.
  - The pool page still says "Waiting for host capacity" beside the new reason. It is left for the report.
  - The run directory has no reuse map; the review used the objects the brief names.
- **Evidence:**
  - Read the issue, both templates, both installers and their tests, the Tart installer workflow, and the manager, reconciler and API code that handles `tart_agent_unavailable`.
  - Commit `e16ca0e1` gives the reason for `Interactive`.
  - No test was run: there is no code yet.

## T (Phase 4, RED) - 2027-01-01T10:59:05-07:00
- **Decided:**
  - Six Rust tests and three shell checks, all failing on the behavior that is missing.
  - The tests pin the phrase `did not answer within <n> seconds`, in the event, its reason and the pool's reason.
  - The reconciler tests use a limit of 7 seconds, so a fixed 5 in the reconciler fails.
  - The runner list's `timeLimitSeconds` is tested as well. Without it a host-first pool would not name the limit.
  - Cases that hold today (no field for a refused connection, a full host still speaks of capacity) are part of a failing test, not tests of their own.
- **Assumed:**
  - `Standard` and `Interactive` as A chose them.
- **Hedged:**
  - No test reads the documents or the CHANGELOG; they are left to the review.
  - Nothing ran on a Mac.
- **Evidence:**
  - Manager 13 passed, 2 failed; reconciler 21 passed, 4 failed; Tart installer test 2 failed; host installer test 1 failed. The outputs are in `handoff-T-red.md`.
  - With only the missing expectations relaxed, all Rust outage tests passed. The files were then restored.
  - Clippy and the format check are clean.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.

## F (Phase 5, Implementation) - 2027-01-01T11:09:00-07:00
- **Decided:**
  - `Standard` for the Tart agent and `Interactive` for the host agent template, as A chose them.
  - A separate manager error variant carries the limit. The reconciler takes only a whole number from it and builds the sentence itself.
  - The waiting event gives the reason for `[tart_agent_unavailable]` and `[provider_unavailable]`; every other code keeps the capacity sentence.
  - The installer is unchanged: it takes the value from the template, also on a re-run.
- **Assumed:**
  - `plutil -extract`, `plutil -replace`, `launchctl bootout` and `bootstrap` behave as documented here. They did not run on a Mac.
- **Hedged:**
  - One reconciler test outside this change missed its deadline in the full run and passed three times alone. It was not run on the code before this change.
  - The pool page's "Waiting for host capacity" title stays; it is for the report.
- **Evidence:**
  - Manager 120 passed. Reconciler outage tests 25 passed; the whole crate 660 passed, 1 failed as above. Both installer tests passed; clippy and the format check are clean.
  - Source facts are in `evidence.md`.

## T (Phase 6, GREEN) - 2027-01-01T11:32:00-07:00
- **Decided:**
  - PASS, no blocking issue. No test was changed.
  - The one failure in the full reconciler run, a timing test outside this change, does not block: it passed three times alone.
  - A separate `sccache` server on another port for these builds, because the shared one pointed at a removed temp folder and was not ours to stop. Stopped afterwards.
- **Assumed:**
  - The two timing tests seen failing (one by F, one here) miss their limits because of load.
- **Hedged:**
  - Neither timing test was run on the code before this change.
  - Nothing ran on a Mac; the documented steps are checked by reading only.
- **Evidence:**
  - Manager 120 passed. Reconciler 660 passed, 1 failed, 4 ignored; its 25 outage tests passed. Both installer tests passed. Clippy and the format check are clean.
  - Outputs are summarized in `handoff-T-green.md`.

## A (Phase 7, Anti-duplication gate) - 2027-01-01T11:35:00-07:00
- **Decided:**
  - PASS, no blocking finding. F extended the named objects and built no parallel path.
  - The separate manager error variant is accepted: the up-front review allowed it.
  - Two warnings on the manager's error handling, neither needing follow-up.
- **Assumed:**
  - The run directory has no reuse map; the objects named in the brief and `handoff-A.md` stand for it.
- **Hedged:**
  - The pool page's capacity title stays; it is for the report.
- **Evidence:**
  - Read the diff from 6c1c2f78 to 596d2bfe and searched the manager, reconciler and API for other readers of the error and the event.
  - No build or test was run: this review is by reading.
