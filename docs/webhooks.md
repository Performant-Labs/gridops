# Webhook deliveries

GridOps records every webhook delivery it receives in `webhook_deliveries`:
GitHub's at `POST /api/webhooks/github` (also `/api/v1/webhooks/github`), and
GitLab's Job Hook at `POST /api/v1/webhooks/gitlab`
([gitlab-runners.md](gitlab-runners.md)). The Webhooks page lists them, and an
administrator can retry a failed one or dismiss the failures.

## Acknowledge first, process in the background

GitHub does not redeliver a delivery whose request was slow or failed, so the
GitHub receiver answers before it processes anything.

- **Receive:** GridOps checks the `X-Hub-Signature-256` signature, records the
  delivery as `received` with its payload in one short write, and answers
  **202**. A delivery id it already recorded is answered 202 and not recorded
  again. A delivery with a bad or missing signature is recorded as `rejected`
  and answered 401; it is never processed.
- **Process:** one background task in the API process takes the recorded
  deliveries one at a time and processes them as before, then marks each
  `processed`, or `failed` with its error. One task, so processing never adds
  concurrent writers.
- GitLab deliveries are still processed inside their request. A GitLab
  delivery that failed is retried by the sweep below like a GitHub one.

## The sweep

The same background task runs a sweep when the API starts and every 30
seconds. A pass takes, oldest first, in batches of 25 (at most 100 a pass):

- signed deliveries still `received` more than a minute after they arrived:
  ones the background task never took, including those recorded just before
  the API stopped or restarted;
- `failed` deliveries whose next attempt is due.

Each failed processing counts an **attempt**. The next attempt waits 30
seconds after the first failure, doubling each time to at most an hour. After
**10** attempts (about three hours) the sweep gives up: the delivery stays
`failed`, with its error, its attempt count and its payload, and an
administrator can still retry it from the Webhooks page. A manual retry that
fails counts an attempt too.

Each pass that did work logs one line with how many deliveries it processed,
how many failed again, and how many it gave up on. The overview shows an alert
while any delivery has been waiting in `received` for more than a minute, next
to the alert for failed deliveries.

Each pass also records its time in the `lastWebhookSweepAt` setting. The
reconciler clears no payload until that setting exists, so after an upgrade
the deliveries left unprocessed are handled before any payload is pruned.

## Retention

The reconciler prunes webhook deliveries during its retention cleanup on each
pass. Only a `processed` delivery is ever pruned.

- **Setting:** `webhookRetentionDays` in the system settings (the "Webhook
  payloads" field on the General settings page, or `GET`/`PUT
  /api/v1/settings`). It defaults to **14** days, and a save accepts **1 to
  3,650**.
- **What goes:**
  - the **payload** of a `processed` delivery received more than
    `webhookRetentionDays` ago. The row (id, event, status, times, error)
    stays, and the Webhooks page shows it without a payload;
  - the **row** of a `processed` delivery received more than **90** days ago,
    whatever the setting.
- **What stays:** a delivery in `received` or `failed`, whatever its age,
  keeps its row and its payload, so it can still be processed. `rejected` and
  `dismissed` deliveries are not pruned either.
- **How:** in batches of 500 rows, one short write each, found through an
  index of exactly the rows to prune, with a 25 ms pause between batches. A
  pass clears at most 20,000 payloads and deletes at most 20,000 rows;
  anything left over goes on the next pass.
- **Disk:** SQLite reuses the space cleared payloads free, so the database
  stops growing, but the file does not shrink. GridOps never runs `VACUUM`
  itself, because it holds the database's write lock for as long as it runs.
  To shrink the file, stop GridOps (the API and the reconciler), take a
  backup, run `sqlite3 <database file> 'VACUUM;'`, and start GridOps again.
  `VACUUM` needs free disk space about the size of the database while it runs.
