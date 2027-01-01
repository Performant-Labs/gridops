# Handoff-D: Phase 2 - Runners that keep a place GitHub gives no answer about (#448)

**Date:** 2027-01-01
**Branch:** issue-0448-held-places
**Mode:** (a) generated low-fi
**Wireframe:** docs/handoffs/0448-held-places/wireframe.html

## Screens & states covered

Section letters are those of the wireframe. The run has no survey; the patterns come from the source files named below.

**Shared steps (section 0).** One text of three numbered steps, the issue's three, used in A, B3, C2 and docs/per-run-runners.md.
The wording in the wireframe is the proposed canonical text. Bold: **Delete runner** and **It also stops a job that is running.**

**A. Pool page: Settings tab, Fleet execution, capacity block** (`src/features/fleet/fleet-profile-section.tsx`, `RunnerLimit`)

| State | Copy | Actions |
| --- | --- | --- |
| One (A1) | Title "1 place is held by a runner GitHub gives no answer about". Body "Since <time>. The runner keeps its machine's capacity until GitHub answers or the runner is removed. In the runner lists its row is marked No answer from GitHub · place held." Then "To clear it by hand" and the steps. | Link "Show the pool's runners" to the pool's Overview. |
| Many (A2) | Title "N places are held by runners GitHub gives no answer about". Body "The first since <time>. Each runner keeps ... their rows are marked ...". Then "To clear one by hand" and the steps. | Same link. |
| None (A3) | Nothing added; no "0". | None. |
| Unreadable (A4) | "Whether runners GitHub gives no answer about hold places is unknown right now." No callout. | None. |
| Loading, failed request, field not sent | As today; nothing added. | None. |

Callout tone `warning`, placed after the limit sentence and before the empty-places notice.

**B. Runner row and details panel** (`src/features/runners/runner-row.tsx`)

- Marked, `sm` and up (B1): badge "No answer from GitHub · place held" with a warning dot or icon; tooltip with the time and "Open the row for the steps to clear it."
- Marked, below `sm` (B2): the line under the name reads "No answer from GitHub · place held" in place of the job or repository.
- Marked, details panel (B3): a warning callout above the property list, titled "GitHub gives no answer about this runner", with the time, the machine's name ("its machine" if unknown) and the steps. It must wrap; do not put it in the truncating `dl` rows.
- Marked, viewer without `canManage`: one more line under the steps, "You can't manage this runner. Ask someone who can to delete it."
- Row menu (B4): unchanged, including Delete runner's confirm dialog.
- Not marked (busy, answered since, place released, gone) (B5): exactly as today.

**C. Pool Events** (`src/features/runner-pools/pool-events.tsx`; Overview "Recent activity" and the Activity tab)

- `runner.github_unanswered_limit` is titled "GitHub gives no answer", with an always-visible second line: "From then on the runner keeps its place until GitHub answers or the runner is removed. How to clear it by hand".
- `runner.github_answered` is titled "GitHub answers again". No extra line.
- The titles are short because the event column truncates. Event messages, level dots and metadata are unchanged.
- "How to clear it by hand" (C2) opens a dialog, "Clear a runner by hand", holding the steps. The click must not also expand the event row.
- Events empty, loading and error states: unchanged.

**Copy rule.** Do not call these runners "silent" in the console or the docs: docs/per-run-runners.md already uses **Silent** for a machine that sends no heartbeat. "Silent runner" is the brief's working term only.
The UI also names no duration ("for 10 minutes"): the time shown is the mark's time, and a suspended installation marks a runner at once.

## Existing components/patterns reused

- `Callout` (tone `warning`) and the muted "unknown right now" sentence, as `RunnerLimit` does for `emptyPlaces`.
- `formatDateTime` for the pool block's time; the details panel's existing `toLocaleString` style.
- `Badge`, `Tooltip`, `SheetContent` and the md-hidden second line of `RunnerRow`.
- `PoolEventTable` rows; `Dialog` and `DialogContent` from `src/components/ui/dialog.tsx`.
- Suggested: one small component for the three steps, used by A, B3 and C2, so the console holds the text once.

## Open questions for approval

Each has a default drawn in the wireframe; approving the wireframe accepts the defaults.

1. **Who sees the pool count, and when.** The capacity block is on the Settings tab, is for system administrators only, and shows only while fleet execution is enabled for the pool. A pool switched off with runners still holding places would show the row marks but no count. Default: keep the existing gating, as the brief places it there.
2. **Where "a link to the steps" leads.** Default: a dialog opened in place (C2). A link to the Settings tab would be empty for non-administrators, and for an old event whose runner has since been answered.
3. **Delete confirm dialog.** It does not say that a running job is stopped. Default: unchanged; step 3 says it beside the menu, which the brief allows.
4. **Wide-row label length.** Default: "No answer from GitHub · place held", so the row itself says both facts the brief asks for.

Noticed, outside this story: the 5-minute event `runner.github_unanswered` still shows its raw name in words ("runner.github unanswered") in the Events.

## Approval

[To be filled by O: "Approved by operator <ISO timestamp>" — D does not self-approve.]
