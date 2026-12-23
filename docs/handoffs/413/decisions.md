# Decisions: #413 and #418

## T (Phase 4, RED) - 2026-12-23T09:40:00-07:00
- **Decided:**
  - The pass is `upkeep(&Store, max_bytes, &Policy, &Starts)`; the record of starts is `activity::Starts`, one per process.
  - A warm-up's fetch and routine checks do not count as starts: they repeat every few minutes, so no moment would be quiet.
  - A failed `gc` does not renew the marker.
  - The peak warns strictly over 80% of the cap, like the end figure.
  - One existing test no longer compares the runner's script between memory and disk, since the brief makes them differ.
- **Assumed:**
  - The bound counts from the start of the pass's wait, once for all its due mirrors.
- **Hedged:**
  - The real-Docker test compiles and was not run, as the brief asks.
  - Whether "want refs dropped" survives a restart is left open; the brief does not say.
  - For about 10 minutes two of T's test runs overlapped, so up to four build jobs ran instead of two. The runner script now
    refuses a second run; the results of that round were discarded and repeated.
  - Build limits: runs up to 08:57 MST kept to GREEN and load under 30. The coordinating session then sent looser limits
    (GREEN or YELLOW, load under 40), and the runs after that used those, the final one included.
- **Evidence:**
  - 16 new tests fail on behavior; a scratch prototype passes them; 14 single faults were each caught (`handoff-T-red.md`).
