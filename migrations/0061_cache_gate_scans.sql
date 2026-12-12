-- #344 (a): the daily cache-gate scan's latest result for each repository
-- that ran a job on a GridOps runner in the last 30 days. The reconciler's
-- scan replaces a repository's rows in one short transaction and deletes the
-- rows of repositories that left that set; the API maps them to live
-- concerns (`gridops_core::cache_gate::concerns`).

-- One row per repository: whether the latest scan could read it.
-- `unscanned_since` is when the scans started failing to read it, kept
-- across scans that still can't.
CREATE TABLE cache_gate_scans (
  repository_id INTEGER PRIMARY KEY NOT NULL
    REFERENCES repositories(id) ON DELETE CASCADE,
  scanned_at INTEGER NOT NULL,
  outcome TEXT NOT NULL CHECK (outcome IN ('scanned', 'unscanned')),
  reason TEXT,
  unscanned_since INTEGER,
  CHECK (
    (outcome = 'scanned' AND reason IS NULL AND unscanned_since IS NULL)
    OR (outcome = 'unscanned' AND reason IS NOT NULL AND unscanned_since IS NOT NULL)
  )
);

-- The latest scan's findings: the checker's rendered message, and when a
-- scan first found it, kept while it persists. A file that could not be
-- parsed is a row with rule 'parse-error', no job or step, and the parser's
-- message.
CREATE TABLE cache_gate_findings (
  id INTEGER PRIMARY KEY,
  repository_id INTEGER NOT NULL
    REFERENCES repositories(id) ON DELETE CASCADE,
  file TEXT NOT NULL,
  job TEXT,
  step INTEGER,
  rule TEXT NOT NULL,
  message TEXT NOT NULL,
  first_seen_at INTEGER NOT NULL
);

-- A finding is its (repository, file, job, step, rule); also the scan's
-- per-repository read and delete.
CREATE UNIQUE INDEX cache_gate_findings_identity_idx ON cache_gate_findings (
  repository_id, file, COALESCE(job, ''), COALESCE(step, -1), rule
);
