//! The daily cache-gate scan (#344 (a)).
//!
//! Once a day, jittered, on its own worker: every repository that ran a job
//! on a `GridOps` runner in the last 30 days is read from its default branch
//! through GitHub's contents API (`.github/workflows/*.yml|yaml` and
//! `.github/actions/**/action.yml|yaml`), checked with
//! `gridops_core::cache_gate::check`, and its result stored as the latest
//! scan (`cache_gate_scans`, `cache_gate_findings`, migration 0060). The API
//! maps those rows to live concerns.
//!
//! Each repository is read with a token minted for it alone, with
//! `contents: read`, by the `GridOps` App the reconciler already holds
//! ([`app_credentials`]). With no App credential the scan is off and says so
//! in one log line. Repositories are read one at a time, each within
//! [`REPOSITORY_TIMEOUT`]. A repository GitHub won't let the scan read is
//! "could not scan", never a pass; a rate limit also stops the pass, and the
//! next day's scan starts again.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use base64::Engine as _;
use gridops_core::cache_gate::{self, PARSE_ERROR_RULE, ParseError, Report};
use gridops_core::github::GitHubAnswer;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use super::{Reconciler, Repository, Result, app_credentials, now_millis, retry_when_busy};

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

/// A repository is scanned while it has had a job on a `GridOps` runner this
/// recently.
const WINDOW_MS: i64 = 30 * DAY_MS;

/// The `settings` row holding when the next scan is due (epoch ms).
const NEXT_SCAN_SETTING: &str = "cacheGateScanNextAt";

/// The next scan is a day after the last one began, plus up to this much at
/// random, so the scans of several installations of `GridOps` (and the day's
/// other GitHub traffic) don't line up.
const JITTER_MS: i64 = 2 * 60 * 60 * 1_000;

/// With no scan scheduled yet (a new install, or the first start with this
/// scan), the first one is due this long after the start, plus the jitter.
const FIRST_SCAN_DELAY_MS: i64 = 10 * 60 * 1_000;

/// After a scan that failed (a database error), the next try.
const RETRY_MS: i64 = 60 * 60 * 1_000;

/// How often the worker looks at the schedule.
const SCHEDULE_CHECK_INTERVAL: Duration = Duration::from_mins(10);

/// How long one repository's reads may take; past it, it could not be
/// scanned this time.
const REPOSITORY_TIMEOUT: Duration = Duration::from_secs(120);

/// Most directories listed, and files read, per repository. A repository
/// past either could not be scanned, rather than scanned in part.
const MAX_LISTINGS: usize = 200;
const MAX_FILES: usize = 300;

/// How a scan pass ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanPass {
    /// No `GridOps` App credential: nothing was read or written.
    Off,
    /// Every repository was scanned or recorded as could not scan.
    Finished,
    /// GitHub rate-limited a request; the pass stopped there.
    RateLimited,
}

/// Runs a scan when one is due (`cacheGateScanNextAt`), for ever. The next
/// one is set before a scan starts, so a restart during a scan doesn't start
/// it again at once.
pub(crate) async fn worker(app: Reconciler) {
    loop {
        if let Err(error) = run_when_due(&app).await {
            tracing::warn!(error = ?error, "cache-gate scan failed");
            let retry = now_millis().saturating_add(RETRY_MS);
            if let Err(error) = schedule(&app.database, retry).await {
                tracing::warn!(error = ?error, "could not schedule the next cache-gate scan");
            }
        }
        tokio::time::sleep(SCHEDULE_CHECK_INTERVAL).await;
    }
}

async fn run_when_due(app: &Reconciler) -> Result<()> {
    let now = now_millis();
    let due: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key=?")
        .bind(NEXT_SCAN_SETTING)
        .fetch_optional(&app.database)
        .await?;
    let due = due.and_then(|value| serde_json::from_str::<i64>(&value).ok());
    match due {
        None => {
            let first = now
                .saturating_add(FIRST_SCAN_DELAY_MS)
                .saturating_add(rand::random_range(0..JITTER_MS));
            schedule(&app.database, first).await
        }
        Some(due) if now < due => Ok(()),
        Some(_) => {
            let next = now
                .saturating_add(DAY_MS)
                .saturating_add(rand::random_range(0..JITTER_MS));
            schedule(&app.database, next).await?;
            scan_once(app, now).await.map(|_| ())
        }
    }
}

async fn schedule(database: &SqlitePool, at: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO settings (key,value,updated_at) VALUES (?,?,?)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
    )
    .bind(NEXT_SCAN_SETTING)
    .bind(at.to_string())
    .bind(now_millis())
    .execute(database)
    .await?;
    Ok(())
}

/// One scan at `now` (epoch ms): the time it records as `scanned_at`, a new
/// finding's `first_seen_at` and a new `unscanned_since`, and the end of the
/// 30-day window.
///
/// # Errors
/// A database read or write failed.
pub(crate) async fn scan_once(app: &Reconciler, now: i64) -> Result<ScanPass> {
    let Some((app_id, private_key)) = app_credentials(app).await? else {
        tracing::info!("cache-gate scan is off: no GridOps GitHub App credential is configured");
        return Ok(ScanPass::Off);
    };
    let repositories = recent_repositories(&app.database, now).await?;
    forget_others(&app.database, &repositories).await?;

    let (mut scanned, mut unscanned, mut findings) = (0_usize, 0_usize, 0_usize);
    for repository in &repositories {
        let read = tokio::time::timeout(
            REPOSITORY_TIMEOUT,
            read_repository(app, &app_id, &private_key, repository),
        )
        .await
        .unwrap_or_else(|_| {
            Err(Interrupted::Unreadable(format!(
                "reading it took over {} seconds",
                REPOSITORY_TIMEOUT.as_secs()
            )))
        });
        let reason = match read {
            Ok(files) => {
                let mut report = cache_gate::check(&files.files);
                report.parse_errors.extend(files.too_large);
                report
                    .parse_errors
                    .sort_by(|left, right| left.file.cmp(&right.file));
                findings += report.findings.len() + report.parse_errors.len();
                scanned += 1;
                retry_when_busy(|| record_scanned(&app.database, repository.id, now, &report))
                    .await?;
                tracing::debug!(repository = %repository.full_name, findings = report.findings.len(), parse_errors = report.parse_errors.len(), "cache-gate scan read the repository");
                continue;
            }
            Err(Interrupted::RateLimited(reason)) => {
                let reason = format!(
                    "GitHub's rate limit stopped the scan ({reason}); the next day's scan tries again"
                );
                retry_when_busy(|| record_unscanned(&app.database, repository.id, now, &reason))
                    .await?;
                tracing::info!(repository = %repository.full_name, scanned, "cache-gate scan stopped on GitHub's rate limit; the next day's scan starts again");
                return Ok(ScanPass::RateLimited);
            }
            Err(Interrupted::Unreadable(reason)) => reason,
            Err(Interrupted::Failed(error)) => {
                tracing::debug!(repository = %repository.full_name, error = ?error, "cache-gate scan could not read the repository");
                format!("the read failed: {error:#}")
            }
        };
        unscanned += 1;
        tracing::debug!(repository = %repository.full_name, reason = %reason, "cache-gate scan could not scan the repository");
        retry_when_busy(|| record_unscanned(&app.database, repository.id, now, &reason)).await?;
    }
    tracing::info!(scanned, unscanned, findings, "cache-gate scan finished");
    Ok(ScanPass::Finished)
}

/// The repositories with a job on a `GridOps` runner that completed in the 30
/// days before `now`, under the GitHub sync's filter (not archived, its
/// installation not suspended). A job is on a `GridOps` runner when its
/// runner is a `runners` row with a placement, as the speed check joins
/// them; one on a GitHub-hosted runner has no such row. Read on
/// `workflow_jobs_completed_idx`.
async fn recent_repositories(database: &SqlitePool, now: i64) -> Result<Vec<Repository>> {
    Ok(sqlx::query_as::<_, Repository>(
        "SELECT repo.id,repo.installation_id,repo.owner,repo.name,repo.full_name
           FROM repositories repo JOIN installations i ON i.id=repo.installation_id
          WHERE repo.archived=0 AND i.suspended_at IS NULL
            AND repo.id IN (
                  SELECT run.repository_id FROM workflow_jobs job
                    JOIN workflow_runs run ON run.id=job.run_id
                   WHERE job.completed_at>=? AND job.runner_id IS NOT NULL
                     AND EXISTS (
                           SELECT 1 FROM runners r
                             JOIN workload_placements p ON p.runner_id=r.id
                            WHERE r.github_runner_id=job.runner_id))
          ORDER BY repo.id",
    )
    .bind(now.saturating_sub(WINDOW_MS))
    .fetch_all(database)
    .await?)
}

/// Deletes the latest-scan rows of every repository not in `repositories`:
/// one that left the 30-day set.
async fn forget_others(database: &SqlitePool, repositories: &[Repository]) -> Result<()> {
    let ids = serde_json::to_string(
        &repositories
            .iter()
            .map(|repository| repository.id)
            .collect::<Vec<_>>(),
    )?;
    let mut transaction = database.begin().await?;
    for statement in [
        "DELETE FROM cache_gate_findings WHERE repository_id NOT IN (SELECT value FROM json_each(?))",
        "DELETE FROM cache_gate_scans WHERE repository_id NOT IN (SELECT value FROM json_each(?))",
    ] {
        sqlx::query(statement)
            .bind(&ids)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Stores a scan that read the repository: its scan row, and its findings
/// and parse errors in place of the last scan's. A finding still found keeps
/// its `first_seen_at`; a fixed one's row is gone.
async fn record_scanned(
    database: &SqlitePool,
    repository_id: i64,
    now: i64,
    report: &Report,
) -> Result<()> {
    let mut transaction = database.begin().await?;
    // The first statement writes, so the transaction holds the write lock
    // before it reads the rows it replaces.
    sqlx::query(
        "INSERT INTO cache_gate_scans (repository_id,scanned_at,outcome,reason,unscanned_since)
         VALUES (?,?,'scanned',NULL,NULL)
         ON CONFLICT(repository_id) DO UPDATE SET scanned_at=excluded.scanned_at,
           outcome='scanned',reason=NULL,unscanned_since=NULL",
    )
    .bind(repository_id)
    .bind(now)
    .execute(&mut *transaction)
    .await?;
    let first_seen: HashMap<(String, Option<String>, Option<i64>, String), i64> = sqlx::query_as::<
        _,
        (String, Option<String>, Option<i64>, String, i64),
    >(
        "SELECT file,job,step,rule,first_seen_at FROM cache_gate_findings WHERE repository_id=?",
    )
    .bind(repository_id)
    .fetch_all(&mut *transaction)
    .await?
    .into_iter()
    .map(|(file, job, step, rule, first_seen_at)| ((file, job, step, rule), first_seen_at))
    .collect();
    sqlx::query("DELETE FROM cache_gate_findings WHERE repository_id=?")
        .bind(repository_id)
        .execute(&mut *transaction)
        .await?;

    let rows = report
        .findings
        .iter()
        .map(|finding| -> Result<_> {
            Ok((
                finding.file.clone(),
                Some(finding.job.clone()),
                Some(i64::try_from(finding.step)?),
                finding.rule.id().to_owned(),
                finding.message.as_str(),
            ))
        })
        .chain(report.parse_errors.iter().map(|error| {
            Ok((
                error.file.clone(),
                None,
                None,
                PARSE_ERROR_RULE.to_owned(),
                error.message.as_str(),
            ))
        }));
    for row in rows {
        let (file, job, step, rule, message) = row?;
        let key = (file, job, step, rule);
        let first_seen_at = first_seen.get(&key).copied().unwrap_or(now);
        let (file, job, step, rule) = key;
        sqlx::query(
            "INSERT INTO cache_gate_findings (repository_id,file,job,step,rule,message,first_seen_at)
             VALUES (?,?,?,?,?,?,?)",
        )
        .bind(repository_id)
        .bind(file)
        .bind(job)
        .bind(step)
        .bind(rule)
        .bind(message)
        .bind(first_seen_at)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Stores a scan that could not read the repository. `unscanned_since` is
/// kept while the scans still can't; the last findings read are kept too,
/// with their first sightings, until a scan reads it again: a day GitHub
/// would not answer is not a fix.
async fn record_unscanned(
    database: &SqlitePool,
    repository_id: i64,
    now: i64,
    reason: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO cache_gate_scans (repository_id,scanned_at,outcome,reason,unscanned_since)
         VALUES (?1,?2,'unscanned',?3,?2)
         ON CONFLICT(repository_id) DO UPDATE SET scanned_at=excluded.scanned_at,
           outcome='unscanned',reason=excluded.reason,
           unscanned_since=CASE WHEN cache_gate_scans.outcome='unscanned'
                                THEN cache_gate_scans.unscanned_since
                                ELSE excluded.unscanned_since END",
    )
    .bind(repository_id)
    .bind(now)
    .bind(reason)
    .execute(database)
    .await?;
    Ok(())
}

/// Why a repository's read stopped.
enum Interrupted {
    /// GitHub rate-limited a request: the pass stops.
    RateLimited(String),
    /// GitHub would not let it be read (gone, a token refused, forbidden):
    /// could not scan, with the reason.
    Unreadable(String),
    /// No answer came, or a bad one: could not scan.
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for Interrupted {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

/// A repository's scanned files, and those too large to read.
struct Files {
    files: Vec<(String, Vec<u8>)>,
    too_large: Vec<ParseError>,
}

#[derive(Deserialize)]
struct RepositoryMetadata {
    default_branch: String,
}

/// An entry of a contents listing.
#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
}

/// A file from the contents API.
#[derive(Deserialize)]
struct FileContent {
    #[serde(default)]
    encoding: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    size: u64,
}

/// Reads a repository's scanned files from its default branch, with a token
/// for it alone that can only read contents.
async fn read_repository(
    app: &Reconciler,
    app_id: &str,
    private_key: &str,
    repository: &Repository,
) -> std::result::Result<Files, Interrupted> {
    let token = match app
        .github
        .try_scoped_installation_token(
            repository.installation_id,
            app_id,
            private_key,
            &repository.name,
            json!({ "contents": "read" }),
        )
        .await?
    {
        Ok(token) => token,
        Err(answer) if answer.rate_limited => {
            return Err(Interrupted::RateLimited(answer.reason()));
        }
        Err(answer) => {
            return Err(Interrupted::Unreadable(format!(
                "GitHub refused the GridOps App a contents-read token for it ({}); check that the installation accepted the Contents permission",
                answer.reason()
            )));
        }
    };
    let reader = Reader {
        app,
        token: &token,
        base: format!(
            "/repos/{}/{}",
            encode(&repository.owner),
            encode(&repository.name)
        ),
    };
    let metadata = reader.get(&reader.base).await?.ok_or_else(|| {
        Interrupted::Unreadable("GitHub answered 404 Not Found for it".to_owned())
    })?;
    let branch = metadata
        .json::<RepositoryMetadata>()
        .map_err(|error| Interrupted::Failed(error.context("invalid GitHub repository")))?
        .default_branch;

    let mut paths = Vec::new();
    let mut too_large = Vec::new();
    let mut listings = 0;
    // (directory, whether its subdirectories are read): the workflows
    // directory's own files, and every directory under the actions one.
    let mut directories = VecDeque::from([
        (".github/workflows".to_owned(), false),
        (".github/actions".to_owned(), true),
    ]);
    while let Some((directory, recurse)) = directories.pop_front() {
        listings += 1;
        if listings > MAX_LISTINGS {
            return Err(Interrupted::Unreadable(format!(
                "it has over {MAX_LISTINGS} directories to list"
            )));
        }
        for entry in reader.list(&directory, &branch).await? {
            match entry.kind.as_str() {
                "dir" if recurse => directories.push_back((entry.path, true)),
                "file" if cache_gate::is_scanned(&entry.path) => {
                    if entry.size > cache_gate::MAX_FILE_BYTES as u64 {
                        too_large.push(cache_gate::too_large(&entry.path, entry.size));
                    } else {
                        paths.push(entry.path);
                    }
                }
                _ => {}
            }
        }
    }
    if paths.len() > MAX_FILES {
        return Err(Interrupted::Unreadable(format!(
            "it has over {MAX_FILES} workflow and action files"
        )));
    }

    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(answer) = reader.get(&reader.contents(&path, &branch)).await? else {
            // Gone since the listing: the next scan sees the change.
            continue;
        };
        let file: FileContent = answer
            .json()
            .map_err(|error| Interrupted::Failed(error.context("invalid GitHub file")))?;
        match (file.encoding.as_deref(), file.content) {
            (Some("base64"), Some(content)) => {
                let compact: String = content.split_whitespace().collect();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(compact)
                    .map_err(|error| {
                        Interrupted::Failed(
                            anyhow::Error::new(error).context("invalid GitHub file"),
                        )
                    })?;
                files.push((path, bytes));
            }
            // GitHub leaves a large file's content out (`encoding: none`).
            _ => too_large.push(cache_gate::too_large(&path, file.size)),
        }
    }
    Ok(Files { files, too_large })
}

/// Reads one repository with its token.
struct Reader<'a> {
    app: &'a Reconciler,
    token: &'a str,
    /// `/repos/{owner}/{repo}`, encoded.
    base: String,
}

impl Reader<'_> {
    /// The contents API path of `path` on `branch`.
    fn contents(&self, path: &str, branch: &str) -> String {
        let path = path.split('/').map(encode).collect::<Vec<_>>().join("/");
        format!("{}/contents/{path}?ref={}", self.base, encode(branch))
    }

    /// A GET: the answer, `None` for a 404, a stop for a rate limit or any
    /// other refusal.
    async fn get(&self, path: &str) -> std::result::Result<Option<GitHubAnswer>, Interrupted> {
        let answer = self.app.github.try_get(path, self.token).await?;
        if answer.rate_limited {
            return Err(Interrupted::RateLimited(answer.reason()));
        }
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !answer.status.is_success() {
            return Err(Interrupted::Unreadable(answer.reason()));
        }
        Ok(Some(answer))
    }

    /// The entries of `directory` on `branch`; none when it doesn't exist
    /// (a repository with no `.github/actions`, or no `.github` at all, is
    /// scanned and clean) or is not a directory.
    async fn list(
        &self,
        directory: &str,
        branch: &str,
    ) -> std::result::Result<Vec<Entry>, Interrupted> {
        let Some(answer) = self.get(&self.contents(directory, branch)).await? else {
            return Ok(Vec::new());
        };
        match answer
            .json::<Value>()
            .map_err(|error| Interrupted::Failed(error.context("invalid GitHub listing")))?
        {
            Value::Array(entries) => entries
                .into_iter()
                .map(|entry| {
                    serde_json::from_value(entry).map_err(|error| {
                        Interrupted::Failed(
                            anyhow::Error::new(error).context("invalid GitHub listing"),
                        )
                    })
                })
                .collect(),
            _ => Ok(Vec::new()),
        }
    }
}

/// One path segment or query value, percent-encoded: everything but RFC
/// 3986's unreserved characters.
fn encode(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}
