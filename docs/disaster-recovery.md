# Disaster recovery

GridOps keeps operational state, encrypted GitHub credentials, audit history,
and retained runner metadata in SQLite. A database backup is only useful when
its matching `GRIDOPS_ENCRYPTION_KEY` is retained separately.

## Create and verify a backup

Download a backup from **Settings**, store it in an encrypted location, and
verify it before an incident:

```sh
sqlite3 gridops-backup-20260728.sqlite 'PRAGMA integrity_check;'
```

The expected output is `ok`. Run this check after each scheduled backup and
periodically restore it into a disposable GridOps environment.

## Restore into a replacement instance

Do not overwrite a live database. Stop the API, reconciler, and manager first,
then restore to a new path using the guarded helper:

```sh
./scripts/restore-database-backup.sh \
  ./gridops-backup-20260728.sqlite \
  ./data/recovered-gridops.sqlite
```

The helper refuses to overwrite a database, copies the backup to the target
filesystem, runs SQLite's integrity check, and writes the restored database
with mode `0600`.

Set `GRIDOPS_DATABASE_PATH` to the new path and provide the exact
`GRIDOPS_ENCRYPTION_KEY` that protected the original instance. Start the API,
manager, and reconciler, then verify:

```sh
curl --fail http://127.0.0.1:8080/api/health
```

Sign in, confirm installations and runner pools are visible, and check the
audit log before returning traffic to the restored instance. Rotate the session
secret and any manager or Tart-agent bearer tokens if the recovery event may
have exposed the previous deployment configuration.

## Upgrade a large database

The API and the reconciler both apply the database migrations when they start,
before they do anything else. An index migration holds SQLite's write lock
while it reads its whole table, and other writers give up after 5 seconds.
Migrations `0063` to `0067` (#402) each index one table, or a few small ones:

| Migration | Reads | On a test database, on a fast SSD |
|---|---|---|
| `0063` | all of `fleet_events` | 3.0 s for 1.8 million rows |
| `0064` | all of `host_commands` | 4.1 s for 800,000 rows |
| `0065` | all of `runner_events` | 0.5 s |
| `0066` | all of `workload_intents` | 0.2 s for 200,000 rows |
| `0067` | all of `gitlab_jobs` and `adoption_operations` | depends on `gitlab_jobs` |

What is certain: each migration is its own transaction, so one that is
interrupted is undone alone, and the ones before it are kept. What is only
likely is the time. It is the time your disk takes to read those tables: a few
seconds when the file is in the page cache, and possibly **minutes on a cold
database of about 10 GB**. The lock is released between two migrations, but
only for a moment, so plan for the sum.

Meanwhile:

- **The API** does not listen until the migrations are done, so the web app,
  webhooks and the machines get no answer. Its health check fails, and after
  about a minute the container is `unhealthy`. Nothing restarts it for that,
  and restarting it yourself starts the current index again.
- **`docker compose up -d` without `--no-deps`** stops waiting for an unhealthy
  API and does not start the reconciler. Run it again once the API is healthy.
- **A reconciler that runs or starts meanwhile** can't write. An old one logs
  `database is locked`; a new one exits when its own migration waits for more
  than 5 seconds, and its restart policy starts it again until the API is done.

To keep it short:

1. Back up the database and verify the backup (above).
2. While the old version still runs, read the database file into the page
   cache, **on the host and not in a container**, whose memory limit also limits
   the cache: `cat <data volume>/gridops.sqlite > /dev/null`. This takes no
   lock. It only helps as far as the host has free memory for the tables.
3. Stop the reconciler: `docker compose stop reconciler`.
4. Upgrade the API alone, and wait until its health check passes.
5. Start the new reconciler.

**Rolling back.** An older version refuses to start on a database with
migrations it does not know (`migration 63 was previously applied but is
missing in the resolved migrations`). These five add only indexes, so no
backup has to be restored for them. Stop the API and the reconciler, forget the
migrations, and start the older version:

```sh
sqlite3 gridops.sqlite 'DELETE FROM _sqlx_migrations WHERE version BETWEEN 63 AND 67;'
```

The indexes stay and the older version works with them. Upgrading again finds
them and builds nothing. If the release you roll back from had other
migrations too, restore the backup instead. Migration `0068` (#409) can be taken
out as well, before these: see [Runners for one workflow
run](per-run-runners.md#the-migration).

## Recovery drill

At least quarterly, restore the newest backup into an isolated test directory.
Confirm integrity, sign-in, settings visibility, pool configuration, and a
read-only audit-log view. Do not attach the recovery drill to production
Docker, Tart, or GitHub runner credentials.
