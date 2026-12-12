`FIXTURES.sha256` = SHA-256 of the output of
`find fixtures expected.json rules.md -type f | LC_ALL=C sort | xargs sha256sum`
run in this folder (lines are `<hex>  <path>`). Each repository's tests recompute it, so a copy that drifts from the pinned set fails.
