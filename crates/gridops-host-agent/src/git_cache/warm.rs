//! Keeps the mirrors jobs use warm (#323), so the refresh a job's fetch
//! waits on finds little or nothing to fetch.
//!
//! Each mirror a job used within the window (`GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS`)
//! is warmed every interval (`GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS`),
//! plus up to a quarter of it at random. A warm-up asks GitHub for the
//! repository's default branch (`HEAD`) and branches ([`Proxy::list`]), and
//! fetches into the mirror the tips it lacks of `HEAD` and of each branch
//! whose tip a job asked for within the window ([`Store::warm`]): at depth 1
//! while the mirror is shallow, incrementally once it is whole, each under
//! its want ref, as a job's refresh is.
//!
//! - **No credential, unless a GitHub App is configured.** A job's token is
//!   never kept for a warm-up. Without the App, a warm-up reads only what
//!   GitHub serves without a credential (public repositories): a repository
//!   GitHub refuses (401, 404) is logged once and not warmed again until the
//!   agent restarts; a 403, which GitHub also gives a request over its rate
//!   limit, backs off as a failure.
//! - **With the App (#327)**, every warm-up's listing and fetch carry the
//!   App's token, held in memory and renewed before it expires
//!   ([`super::app`]); never no credential, never a job's. Any refusal of
//!   the token (401, 403, 404) is a failure that backs off and names the
//!   status, and so is a token that cannot be minted: the warm-up never
//!   goes to GitHub without it instead.
//! - **Failures back off**: after the n-th in a row, the next warm-up of that
//!   mirror waits the interval doubled n - 1 times, up to [`BACKOFF_CAP`];
//!   one that succeeds resets the wait to the interval.
//! - **No job waits on it past the request limit.** A warm-up runs only when
//!   no refresh of the mirror runs, and holds its locks as a job's refresh
//!   does; a job that needs a refresh meanwhile waits on it as on any other,
//!   at most the limit.
//! - **A warm-up is not a use.** Only a job's fetch counts toward the window
//!   and toward eviction; what a warm-up fetched counts as served, so the
//!   hourly tidy keeps it while it is warmed.
//!
//! Each warm-up runs in its own task, so one that hangs (each is bounded:
//! the listing's minute, the refresh's hour) holds up no other mirror.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use rand::RngExt as _;
use tokio::sync::mpsc;

use super::{
    app::Token,
    proxy::{Proxy, Unlisted},
    store::{Mirror, Store, Warmed},
};

/// The longest wait between two warm-ups of a mirror that keep failing, or
/// the interval, if that is longer.
const BACKOFF_CAP: Duration = Duration::from_mins(30);
/// How often the warm-up looks for a mirror that is due, as a share of the
/// interval, within these bounds.
const TICK_SHARE: u32 = 4;
const MIN_TICK: Duration = Duration::from_millis(10);
const MAX_TICK: Duration = Duration::from_secs(15);
/// What a warm-up asks GitHub to list: the default branch and the branches.
const LISTED: [&str; 2] = ["HEAD", BRANCHES];
const BRANCHES: &str = "refs/heads/";

/// A mirror's warm-ups.
struct Warmth {
    /// When the next is due; `None`: never (the wait overflowed).
    due: Option<Instant>,
    /// Failed in a row.
    failures: u32,
    /// One is under way.
    running: bool,
    /// GitHub refused to list the repository: it is not warmed again.
    refused: bool,
    /// The branches whose tip a job asked for, and when that was last seen.
    branches: HashMap<String, Instant>,
}

/// A warm-up that ended.
struct Ending {
    mirror: Mirror,
    outcome: Outcome,
    /// The branches whose tip was a commit a job asked for.
    matched: Vec<String>,
    took: Duration,
}

enum Outcome {
    Warmed(Warmed),
    Refused(hyper::StatusCode),
    Failed(anyhow::Error),
}

/// Warms the mirrors jobs used within `window`, every `interval`, for as
/// long as the agent runs: with the GitHub App's `token` when there is one
/// (#327), with no credential otherwise.
pub(super) async fn run(
    store: Arc<Store>,
    proxy: Arc<Proxy>,
    token: Option<Arc<Token>>,
    interval: Duration,
    window: Duration,
) {
    let tick = (interval / TICK_SHARE).clamp(MIN_TICK, MAX_TICK);
    let mut ticks = tokio::time::interval(tick);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (ended, mut endings) = mpsc::unbounded_channel();
    let mut mirrors: HashMap<PathBuf, Warmth> = HashMap::new();
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                start_due(&store, &proxy, token.as_ref(), interval, &mut mirrors, &ended);
            }
            Some(ending) = endings.recv() => {
                end(&store, interval, window, &mut mirrors, ending);
            }
        }
    }
}

/// Starts a warm-up of each mirror a job used within the window that is
/// due, has none under way and was not refused; forgets the others.
fn start_due(
    store: &Arc<Store>,
    proxy: &Arc<Proxy>,
    token: Option<&Arc<Token>>,
    interval: Duration,
    mirrors: &mut HashMap<PathBuf, Warmth>,
    ended: &mpsc::UnboundedSender<Ending>,
) {
    let now = Instant::now();
    let used = store.job_uses();
    let current: HashSet<&PathBuf> = used.iter().map(|(mirror, _)| &mirror.path).collect();
    mirrors.retain(|path, warmth| warmth.refused || warmth.running || current.contains(path));
    for (mirror, wants) in &used {
        let warmth = mirrors
            .entry(mirror.path.clone())
            .or_insert_with(|| Warmth {
                due: now.checked_add(wait(interval, 0)),
                failures: 0,
                running: false,
                refused: false,
                branches: HashMap::new(),
            });
        let due = warmth.due.is_some_and(|due| due <= now);
        // An evicted mirror is not made again by a warm-up.
        if warmth.refused || warmth.running || !due || !mirror.path.join("HEAD").is_file() {
            continue;
        }
        warmth.running = true;
        tokio::spawn(warm(
            Arc::clone(store),
            Arc::clone(proxy),
            token.cloned(),
            mirror.clone(),
            wants.clone(),
            warmth.branches.keys().cloned().collect(),
            ended.clone(),
        ));
    }
}

/// One warm-up of `mirror`: GitHub's listing, then the tips the mirror
/// lacks of `HEAD`, of the branches whose tip is one of `wants` (what jobs
/// asked for within the window) and of the `tracked` branches. With the
/// App's `token`, both carry its header, got first; a warm-up that cannot
/// get it fails.
async fn warm(
    store: Arc<Store>,
    proxy: Arc<Proxy>,
    token: Option<Arc<Token>>,
    mirror: Mirror,
    wants: HashSet<String>,
    tracked: HashSet<String>,
    ended: mpsc::UnboundedSender<Ending>,
) {
    let began = Instant::now();
    let credential = match &token {
        Some(token) => match token.header().await {
            Ok(header) => Some(header),
            Err(error) => {
                let _ = ended.send(Ending {
                    mirror,
                    outcome: Outcome::Failed(error),
                    matched: Vec::new(),
                    took: began.elapsed(),
                });
                return;
            }
        },
        None => None,
    };
    let listed = proxy.list(&mirror, &LISTED, credential.as_ref()).await;
    let (outcome, matched) = match listed {
        Err(Unlisted::Refused(status)) => (Outcome::Refused(status), Vec::new()),
        Err(Unlisted::Failed(error)) => (Outcome::Failed(error), Vec::new()),
        Ok(refs) => {
            let matched: Vec<String> = refs
                .iter()
                .filter(|(name, id)| name.starts_with(BRANCHES) && wants.contains(id))
                .map(|(name, _)| name.clone())
                .collect();
            let mut tips: Vec<String> = Vec::new();
            for (name, id) in &refs {
                let warmed = name == "HEAD" || tracked.contains(name) || matched.contains(name);
                if warmed && !tips.contains(id) {
                    tips.push(id.clone());
                }
            }
            let outcome = match store.warm(&mirror, &tips, credential.as_ref()).await {
                Ok(warmed) => Outcome::Warmed(warmed),
                Err(error) => Outcome::Failed(error),
            };
            (outcome, matched)
        }
    };
    drop(credential);
    let _ = ended.send(Ending {
        mirror,
        outcome,
        matched,
        took: began.elapsed(),
    });
}

/// Records a warm-up that ended, logs it and sets when the next is due.
fn end(
    store: &Store,
    interval: Duration,
    window: Duration,
    mirrors: &mut HashMap<PathBuf, Warmth>,
    ending: Ending,
) {
    let Ending {
        mirror,
        outcome,
        matched,
        took,
    } = ending;
    let Some(warmth) = mirrors.get_mut(&mirror.path) else {
        return;
    };
    let now = Instant::now();
    warmth.running = false;
    warmth
        .branches
        .extend(matched.into_iter().map(|name| (name, now)));
    warmth
        .branches
        .retain(|_, seen| now.duration_since(*seen) <= window);
    let name = mirror.name();
    let took = took.as_secs_f64();
    match outcome {
        Outcome::Refused(status) => {
            warmth.refused = true;
            tracing::info!(
                "Git cache: GitHub refuses to list {name} without a credential ({status}), so its mirror is not warmed until the agent restarts; a GitHub App's settings would let the warm-up read it"
            );
        }
        Outcome::Failed(error) => {
            warmth.failures = warmth.failures.saturating_add(1);
            let failures = store.warm_ended(&mirror.path, true);
            let next = wait(interval, warmth.failures);
            warmth.due = now.checked_add(next);
            tracing::warn!(
                "Git cache: warming {name} failed after {took:.1}s ({} in a row, {failures} since the agent started); the next warm-up in {:.1}s: {error:#}",
                warmth.failures,
                next.as_secs_f64()
            );
        }
        Outcome::Warmed(warmed @ (Warmed::Busy | Warmed::Gone)) => {
            // Nothing was done: the wait stays what it was.
            warmth.due = now.checked_add(wait(interval, warmth.failures));
            let why = if matches!(warmed, Warmed::Busy) {
                "a refresh or its upkeep held it"
            } else {
                "it is gone"
            };
            tracing::debug!("Git cache: skipped warming {name}: {why}");
        }
        Outcome::Warmed(warmed) => {
            let after = std::mem::take(&mut warmth.failures);
            let runs = store.warm_ended(&mirror.path, false);
            warmth.due = now.checked_add(wait(interval, 0));
            let again = if after > 0 {
                format!(", after {after} failure(s) in a row")
            } else {
                String::new()
            };
            if let Warmed::Fetched(commits) = warmed {
                tracing::info!(
                    "Git cache: warmed {name}, {commits} commit(s) fetched, in {took:.1}s (warm-up {runs} since the agent started{again})"
                );
            } else if after > 0 {
                tracing::info!(
                    "Git cache: warmed {name}, already current, in {took:.1}s (warm-up {runs} since the agent started{again})"
                );
            } else {
                tracing::debug!("Git cache: warmed {name}, already current, in {took:.1}s");
            }
        }
    }
}

/// The wait before the next warm-up of a mirror after `failures` failed in
/// a row: the interval, doubled once per failure after the first, up to
/// [`BACKOFF_CAP`] (or the interval, if longer); then up to a quarter more
/// at random, so mirrors used together are not all warmed at once.
fn wait(interval: Duration, failures: u32) -> Duration {
    let base = match failures.checked_sub(1) {
        None => interval,
        Some(doublings) => super::backoff(doublings, interval, BACKOFF_CAP.max(interval)),
    };
    let quarter = u64::try_from(base.as_millis() / 4).unwrap_or(u64::MAX);
    base.saturating_add(Duration::from_millis(rand::rng().random_range(0..=quarter)))
}
