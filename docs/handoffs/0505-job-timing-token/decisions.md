# Decisions: #505

## A (Phase 3, up-front plan review) - 2027-01-01T09:06:39-07:00
- **Decided:**
  - BLOCK. The `stale` mark contradicts the exact key set, and the brief does not say whether health's cache and source are
    extended or copied.
  - Recommended: 503 only, with no `stale` key; health's window cache made generic; one new method on `FleetHealthSource`.
  - The rights design (scope last, own marker, one route row, `require_admin`) is accepted as it stands.
- **Assumed:**
  - "No refactor of existing code" in the brief is about the rights files only.
- **Hedged:**
  - `window_rows` also reads the machine rows, which the new route drops. That cost is accepted because health pays it within
    the same 2 s limit; it was not measured.
- **Evidence:**
  - Read #505, the brief, and the files under "Patterns referenced" in `handoff-A.md`. Nothing was built or run.

## A (Phase 3, up-front plan review, round 2) - 2027-01-01T09:11:30-07:00
- **Decided:**
  - PASS. Amendment 1 and the Reuse section resolve every blocking finding of round 1.
  - Four notes for T and F, none blocking: a call counter of its own in the fake, the route's name in the shared log line,
    `computed_at` from `now`, and one row in each of the two route tables.
- **Assumed:**
  - Where an older line of the brief differs from Amendment 1 or the corrections, the newer text governs.
- **Hedged:**
  - The cost of `window_rows` for the new route is still not measured; the 2 s limit and the 30 s cache bound it.
- **Evidence:**
  - Read the amended brief, #505 and the files under "Patterns referenced" in `handoff-A.md`. Nothing was built or run.
