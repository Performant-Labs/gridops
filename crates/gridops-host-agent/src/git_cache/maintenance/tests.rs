//! The upkeep's pass over real mirrors: what it skips and evicts (#303), and
//! when it runs `git gc` (#413).
//!
//! The mirrors are real: a warm-up fetches a commit into each from a
//! repository beside the cache, as every few minutes on a busy machine. What a
//! `gc` did is read from git's own `count-objects` and from the marker of a
//! mirror's last `gc`. The quiet moments come from a record of the test's own.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result, ensure};

use super::{GIT_TIMEOUT, Policy, size, upkeep};
use crate::{
    activity::Starts,
    git_cache::store::{Mirror, Store, USED_MARKER, WANT_REFS, Warmed, git},
};

const HOUR: Duration = Duration::from_hours(1);
const DAY: Duration = Duration::from_hours(24);
/// How long a quiet moment is in these tests.
const WINDOW: Duration = Duration::from_millis(300);
/// A bound that a test which reaches it fails on.
const NEVER: Duration = Duration::from_mins(10);
/// Far more than a pass and a few local git commands take, far less than
/// [`NEVER`].
const LIMIT: Duration = Duration::from_secs(30);
/// What a size limit leaves free: less than the 64 KiB any one [`mirror`] has
/// at least, more than a `gc` adds to a small one.
const ROOM: u64 = 32 << 10;
/// What a mirror keeps the time of its last `gc` in.
const GC_MARKER: &str = "gridops-gc";

/// Nothing is due by its size, a day is the longest interval, and a wait lasts
/// far longer than a test may take.
fn test_policy() -> Policy {
    Policy {
        lock_timeout: Duration::from_millis(200),
        loose_objects: 1_000_000,
        packs: 1_000_000,
        longest: DAY,
        quiet: WINDOW,
        bound: NEVER,
        retry: Duration::from_millis(20),
    }
}

/// One pass, given up after [`LIMIT`]; answers how long it took.
fn run_pass<'a>(
    store: &'a Store,
    max_bytes: u64,
    policy: &'a Policy,
    starts: &'a Starts,
) -> impl Future<Output = Result<Duration>> + 'a {
    let began = Instant::now();
    async move {
        tokio::time::timeout(LIMIT, upkeep(store, max_bytes, policy, starts))
            .await
            .context("the pass did not end")?;
        Ok(began.elapsed())
    }
}

/// `git --git-dir <dir> args`, with an identity for commits.
async fn in_repository(dir: &Path, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut all: Vec<&OsStr> = vec!["--git-dir".as_ref(), dir.as_os_str()];
    all.extend(args.iter().map(OsStr::new));
    let identity = [
        ("user.name", "Test".to_owned()),
        ("user.email", "test@example.com".to_owned()),
    ];
    let input = input.map(|input| input.as_bytes().to_vec());
    let output = git(&all, &identity, input, GIT_TIMEOUT).await?;
    Ok(output.trim().to_owned())
}

async fn bare(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    let init = ["init", "-q", "--bare"].map(OsStr::new);
    let args = [&init[..], &[path.as_os_str()]].concat();
    git(&args, &[], None, GIT_TIMEOUT).await?;
    Ok(())
}

/// A bare mirror of `acme/<repo>` under `root`, 64 KiB, last used at
/// `used`.
async fn mirror(root: &Path, repo: &str, used: SystemTime) -> Result<PathBuf> {
    let path = root
        .join("mirrors")
        .join("github.com")
        .join("acme")
        .join(format!("{repo}.git"));
    bare(&path).await?;
    std::fs::write(path.join("padding"), vec![0_u8; 64 << 10])?;
    std::fs::File::create(path.join(USED_MARKER))?.set_modified(used)?;
    Ok(path)
}

fn ago(age: Duration) -> Result<SystemTime> {
    SystemTime::now().checked_sub(age).context("clock")
}

/// Where [`TestMirror::warmed`] puts the repositories a warm-up fetches from.
pub(in crate::git_cache) fn upstream_url(root: &Path) -> String {
    format!("file://{}", root.join("upstream").display())
}

/// The cache over `root` as an agent that has just started has it.
fn agent(root: &Path) -> Arc<Store> {
    Arc::new(Store::new(
        root.to_path_buf(),
        upstream_url(root),
        None,
        crate::git_cache::DEFAULT_STALL_LIMIT,
    ))
}

/// A mirror a warm-up fetched one commit into.
pub(in crate::git_cache) struct TestMirror {
    of: Mirror,
    path: PathBuf,
    /// The commit.
    pub(in crate::git_cache) tip: String,
}

/// What says whether `git gc` ran on a mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Figures {
    loose: u64,
    packs: u64,
    /// When the marker says its last `gc` finished; `None`: it has no marker.
    marker: Option<SystemTime>,
}

impl TestMirror {
    /// The mirror of `acme/<repo>` after a warm-up fetched the tip of a new
    /// repository of two commits into it, used just now. It is shallow, so no
    /// check of its history runs beside the test.
    pub(in crate::git_cache) async fn warmed(store: &Arc<Store>, repo: &str) -> Result<Self> {
        let upstream = store.root.join("upstream").join("acme");
        let upstream = upstream.join(format!("{repo}.git"));
        bare(&upstream).await?;
        let file = ["hash-object", "-w", "--stdin"];
        let blob = in_repository(&upstream, &file, Some("a file\n")).await?;
        let entry = format!("100644 blob {blob}\tfile\n");
        let tree = in_repository(&upstream, &["mktree"], Some(&entry)).await?;
        let first = in_repository(&upstream, &["commit-tree", &tree, "-m", "1"], None).await?;
        let second = ["commit-tree", &tree, "-p", &first, "-m", "2"];
        let tip = in_repository(&upstream, &second, None).await?;
        in_repository(&upstream, &["update-ref", "refs/heads/main", &tip], None).await?;

        let path = mirror(&store.root, repo, SystemTime::now()).await?;
        let of = Mirror::of(&store.root, "acme", repo).context("a valid name")?;
        ensure!(
            of.path == path,
            "the mirror is not where the cache keeps it"
        );
        let warmed = store.warm(&of, std::slice::from_ref(&tip), None).await?;
        ensure!(
            matches!(warmed, Warmed::Fetched(1)),
            "the warm-up fetched nothing"
        );
        Ok(Self { of, path, tip })
    }

    /// Leaves another loose object that nothing refers to.
    async fn add_loose_object(&self, content: &str) -> Result<String> {
        in_repository(&self.path, &["hash-object", "-w", "--stdin"], Some(content)).await
    }

    /// Leaves another pack, of an object nothing refers to.
    async fn add_pack(&self, content: &str) -> Result<()> {
        let object = self.add_loose_object(content).await?;
        let base = self.path.join("objects").join("pack").join("pack");
        let base = base.display().to_string();
        let pack = ["pack-objects", "-q", &base];
        in_repository(&self.path, &pack, Some(&format!("{object}\n"))).await?;
        in_repository(&self.path, &["prune-packed", "-q"], None).await?;
        Ok(())
    }

    /// Dates its last `gc`.
    fn last_collected(&self, at: SystemTime) -> Result<()> {
        Ok(std::fs::File::create(self.path.join(GC_MARKER))?.set_modified(at)?)
    }

    async fn figures(&self) -> Result<Figures> {
        let counted = in_repository(&self.path, &["count-objects", "-v"], None).await?;
        let figure = |name: &str| {
            counted
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
                .and_then(|value| value.parse().ok())
                .with_context(|| format!("no {name} in {counted}"))
        };
        let marker = std::fs::metadata(self.path.join(GC_MARKER));
        Ok(Figures {
            loose: figure("count")?,
            packs: figure("packs")?,
            marker: marker.ok().and_then(|marker| marker.modified().ok()),
        })
    }

    /// Fails unless no `gc` ran since the mirror had `before`.
    async fn untouched(&self, before: Figures, when: &str) -> Result<()> {
        let now = self.figures().await?;
        ensure!(now == before, "{when}: {before:?} became {now:?}");
        Ok(())
    }

    /// Fails unless a `gc` ran just now: one pack of what the want ref keeps,
    /// nothing loose, and a marker dated now.
    async fn collected(&self, when: &str) -> Result<()> {
        let now = self.figures().await?;
        ensure!(
            (now.loose, now.packs) == (0, 1),
            "{when}: no `git gc` ran: {now:?}"
        );
        let marker = now
            .marker
            .with_context(|| format!("{when}: the `gc` left no {GC_MARKER}"))?;
        let age = SystemTime::now().duration_since(marker);
        ensure!(
            age.as_ref().is_ok_and(|age| *age < LIMIT * 2),
            "{when}: the marker was not renewed: {age:?}"
        );
        Ok(())
    }

    /// Whether a job's fetch could take the mirror's shared lock now, without
    /// waiting. A pass that queued for the exclusive one would stop it.
    fn takes_readers(&self, store: &Store) -> bool {
        let access = Arc::clone(&store.locks(&self.path).access);
        access.try_read_owned().is_ok()
    }
}

/// Waits until a pass evicted the mirror at `path`: it is over with its cheap
/// work, and its lock is taken for that no more.
async fn evicted(path: &Path) -> Result<()> {
    let gone = async {
        while path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The lock is let go just after.
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    tokio::time::timeout(LIMIT, gone)
        .await
        .context("the pass did not evict")
}

fn scratch() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("gridops-git-cache-maintenance-")
        .tempdir()?)
}

/// #303 AC4: a runner that stops reading a pack keeps its mirror's shared
/// lock. A pass gives up on that mirror after the bound, in its tidy and
/// in its eviction alike, and goes on: the next least recently used
/// mirror is evicted in its place, the held one is left alone, and the
/// next pass, the reader gone, takes it.
#[tokio::test]
async fn a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used() -> Result<()>
{
    let root = scratch()?;
    let held = mirror(root.path(), "held", ago(HOUR * 2)?).await?;
    let next = mirror(root.path(), "next", ago(HOUR)?).await?;
    let store = agent(root.path());
    let (policy, starts) = (test_policy(), Starts::default());
    // Over the limit by one byte: removing either mirror is enough.
    let max_bytes = size(&held) + size(&next) - 1;

    let reader = Arc::clone(&store.locks(&held).access).read_owned().await;
    run_pass(&store, max_bytes, &policy, &starts)
        .await
        .context("the pass waited for the mirror a reader holds instead of skipping it")?;
    ensure!(held.is_dir(), "the pass removed the mirror a reader holds");
    ensure!(
        !next.exists(),
        "the pass skipped the held mirror but did not evict the next least recently used"
    );

    drop(reader);
    run_pass(&store, 0, &policy, &starts)
        .await
        .context("the pass waited for a mirror nobody holds")?;
    ensure!(
        !held.exists(),
        "once the reader was gone, the next pass did not evict the mirror it had skipped"
    );
    Ok(())
}

/// The figures the agent runs with: git's own `gc --auto` limits, a day, and a
/// quiet moment of 5 minutes waited for at most 30.
#[test]
fn the_agent_collects_at_gits_own_limits_or_after_a_day_and_waits_half_an_hour_at_most() {
    let policy = Policy::default();
    assert_eq!((policy.loose_objects, policy.packs), (6_700, 50));
    assert_eq!(policy.longest, DAY);
    assert_eq!(policy.quiet, Duration::from_mins(5));
    assert_eq!(policy.bound, Duration::from_mins(30));
}

/// A mirror that a warm-up has just fetched into is left alone while it is
/// under both limits, and collected in the pass that finds it at either.
#[tokio::test]
async fn a_mirror_is_collected_at_enough_loose_objects_or_packs_and_not_for_a_refresh() -> Result<()>
{
    let root = scratch()?;
    let store = agent(root.path());
    let starts = Starts::default();
    let mirror = TestMirror::warmed(&store, "widgets").await?;
    mirror.add_pack("a pack").await?;
    mirror.last_collected(ago(HOUR)?)?;
    let before = mirror.figures().await?;
    ensure!(before.loose > 0 && before.packs == 1, "{before:?}");

    let under = Policy {
        loose_objects: before.loose + 1,
        packs: 2,
        ..test_policy()
    };
    run_pass(&store, u64::MAX, &under, &starts).await?;
    mirror
        .untouched(before, "a pass under both limits, after a refresh")
        .await?;
    let at = Policy {
        loose_objects: before.loose,
        packs: 2,
        ..test_policy()
    };
    run_pass(&store, u64::MAX, &at, &starts).await?;
    mirror.collected("at the limit of loose objects").await?;

    mirror.add_pack("a second pack").await?;
    mirror.add_pack("a third pack").await?;
    mirror.last_collected(ago(HOUR)?)?;
    let before = mirror.figures().await?;
    ensure!((before.loose, before.packs) == (0, 3), "{before:?}");
    let under = Policy {
        loose_objects: 1,
        packs: 4,
        ..test_policy()
    };
    run_pass(&store, u64::MAX, &under, &starts).await?;
    mirror.untouched(before, "one pack under the limit").await?;
    let at = Policy {
        loose_objects: 1,
        packs: 3,
        ..test_policy()
    };
    run_pass(&store, u64::MAX, &at, &starts).await?;
    mirror.collected("at the limit of packs").await
}

/// The day since a mirror's last `gc` is counted from its marker, so an agent
/// that restarts does not begin it again: every pass here is a new agent's.
#[tokio::test]
async fn a_mirror_with_anything_to_collect_is_collected_a_day_after_its_last_gc_across_restarts()
-> Result<()> {
    let root = scratch()?;
    let mirror = TestMirror::warmed(&agent(root.path()), "widgets").await?;
    let (policy, starts) = (test_policy(), Starts::default());
    let first = mirror.figures().await?;
    ensure!(first.loose > 0 && first.marker.is_none(), "{first:?}");

    // One an older build made: the day starts now, once.
    let store = agent(root.path());
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    let seen = mirror.figures().await?;
    let marker = seen
        .marker
        .context("the first pass over a mirror without a marker wrote none")?;
    ensure!(
        SystemTime::now()
            .duration_since(marker)
            .is_ok_and(|age| age < LIMIT * 2),
        "the new marker is not dated now: {marker:?}"
    );
    ensure!(
        std::fs::metadata(mirror.path.join(GC_MARKER))?.len() == 0,
        "the marker counts in the mirror's size"
    );
    mirror
        .untouched(
            Figures {
                marker: seen.marker,
                ..first
            },
            "the first pass over a mirror without a marker",
        )
        .await?;

    mirror.last_collected(ago(HOUR * 23)?)?;
    let before = mirror.figures().await?;
    let store = agent(root.path());
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    mirror.untouched(before, "an hour under a day").await?;

    mirror.last_collected(ago(HOUR * 25)?)?;
    let store = agent(root.path());
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    mirror
        .collected("over a day later, with loose objects")
        .await?;

    // A clock set back.
    mirror.add_pack("another pack").await?;
    let ahead = SystemTime::now().checked_add(HOUR).context("clock")?;
    mirror.last_collected(ahead)?;
    let store = agent(root.path());
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    mirror
        .collected("a marker in the future, with two packs")
        .await?;

    // One pack and nothing else: a rewrite would change nothing.
    mirror.last_collected(ago(DAY * 2)?)?;
    let before = mirror.figures().await?;
    let store = agent(root.path());
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    mirror
        .untouched(before, "two days later, with nothing to collect")
        .await?;

    // The limits do not wait for a marker.
    mirror.add_loose_object("one more").await?;
    std::fs::remove_file(mirror.path.join(GC_MARKER))?;
    let policy = Policy {
        loose_objects: 1,
        ..test_policy()
    };
    let store = agent(root.path());
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    mirror.collected("at a limit, with no marker yet").await
}

/// A want ref nobody asked for in a week goes in the hourly pass, but its
/// objects only at the next `gc` that is due: by the longest interval, even
/// when the mirror is one pack and nothing else says there is anything to
/// collect.
#[tokio::test]
async fn a_dropped_want_ref_forces_no_gc_and_its_objects_go_at_the_longest_interval() -> Result<()>
{
    let root = scratch()?;
    let mirror = TestMirror::warmed(&agent(root.path()), "widgets").await?;
    in_repository(&mirror.path, &["gc", "-q", "--prune=now"], None).await?;
    mirror.last_collected(ago(HOUR)?)?;
    let before = mirror.figures().await?;
    ensure!((before.loose, before.packs) == (0, 1), "{before:?}");
    // An agent that has run for 8 days and served nothing.
    let mut store = Arc::into_inner(agent(root.path())).context("the only one")?;
    store.started = Instant::now().checked_sub(DAY * 8).context("clock")?;
    let (policy, starts) = (test_policy(), Starts::default());

    run_pass(&store, u64::MAX, &policy, &starts).await?;
    let refs = in_repository(&mirror.path, &["for-each-ref", WANT_REFS], None).await?;
    ensure!(refs.is_empty(), "the stale want ref is still there: {refs}");
    mirror
        .untouched(before, "a pass that dropped a want ref")
        .await?;

    mirror.last_collected(ago(DAY * 2)?)?;
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    let kind = in_repository(&mirror.path, &["cat-file", "-t", &mirror.tip], None).await;
    ensure!(
        kind.is_err(),
        "the dropped commit is still in the mirror a day after its last `gc`"
    );
    Ok(())
}

/// A `gc` that fails did not happen: its marker stays, so the next pass tries
/// again, and the pass goes on with the other mirrors.
#[tokio::test]
async fn a_failed_gc_does_not_renew_the_marker_or_end_the_pass() -> Result<()> {
    let root = scratch()?;
    let store = agent(root.path());
    let (policy, starts) = (test_policy(), Starts::default());
    let fails = TestMirror::warmed(&store, "fails").await?;
    let works = TestMirror::warmed(&store, "works").await?;
    for mirror in [&fails, &works] {
        mirror.last_collected(ago(DAY * 2)?)?;
    }
    // git's own lock, held by a process of another machine.
    std::fs::write(fails.path.join("gc.pid"), "1 another-machine.invalid")?;
    let before = fails.figures().await?;
    run_pass(&store, u64::MAX, &policy, &starts).await?;
    fails.untouched(before, "a `gc` that failed").await?;
    works.collected("beside one that failed").await
}

/// Eviction is the hourly work, not the `gc`'s: it runs in a pass that
/// collects nothing, and waits for no quiet moment.
#[tokio::test]
async fn a_pass_that_collects_nothing_still_evicts_and_waits_for_no_quiet_moment() -> Result<()> {
    let root = scratch()?;
    let store = agent(root.path());
    let (policy, starts) = (test_policy(), Starts::default());
    let kept = TestMirror::warmed(&store, "kept").await?;
    kept.last_collected(ago(HOUR)?)?;
    let before = kept.figures().await?;
    let old = mirror(root.path(), "old", ago(HOUR)?).await?;
    let max_bytes = size(&kept.path) + ROOM;

    // A runner is being started for as long as the pass runs.
    let _start = starts.begin();
    run_pass(&store, max_bytes, &policy, &starts).await?;
    ensure!(!old.exists(), "the pass evicted nothing");
    kept.untouched(before, "a pass that only had to evict")
        .await
}

/// On a machine that is never quiet the pass waits for its bound, once for all
/// its due mirrors, then collects them. While it waits it holds none of their
/// locks: a job's fetch and a warm-up take them at once. A mirror that was due
/// but evicted is left gone.
#[tokio::test]
async fn due_mirrors_wait_for_a_quiet_moment_with_no_lock_held_and_are_collected_at_the_bound()
-> Result<()> {
    const BOUND: Duration = Duration::from_secs(10);
    let root = scratch()?;
    let store = agent(root.path());
    let (policy, starts) = (
        Policy {
            bound: BOUND,
            ..test_policy()
        },
        Starts::default(),
    );
    let mirrors = [
        TestMirror::warmed(&store, "first").await?,
        TestMirror::warmed(&store, "second").await?,
    ];
    let old = TestMirror::warmed(&store, "old").await?;
    std::fs::File::create(old.path.join(USED_MARKER))?.set_modified(ago(HOUR)?)?;
    let mut before = Vec::new();
    for mirror in mirrors.iter().chain([&old]) {
        mirror.last_collected(ago(DAY * 2)?)?;
        before.push(mirror.figures().await?);
    }
    let max_bytes = size(&mirrors[0].path) + size(&mirrors[1].path) + ROOM;

    let _start = starts.begin();
    let pass = run_pass(&store, max_bytes, &policy, &starts);
    let watch = async {
        evicted(&old.path).await?;
        let waiting = Instant::now();
        for (mirror, before) in mirrors.iter().zip(&before) {
            mirror
                .untouched(*before, "while a runner was being started")
                .await?;
            let warmed = store
                .warm(&mirror.of, std::slice::from_ref(&mirror.tip), None)
                .await?;
            ensure!(
                matches!(warmed, Warmed::Current),
                "the waiting pass kept a warm-up from the mirror"
            );
        }
        while waiting.elapsed() < BOUND / 2 {
            for mirror in &mirrors {
                ensure!(
                    mirror.takes_readers(&store),
                    "the waiting pass kept a job's fetch from {} {:?} into its wait",
                    mirror.of.name(),
                    waiting.elapsed()
                );
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    };
    let (took, ()) = tokio::try_join!(pass, watch)?;
    ensure!(
        took >= BOUND,
        "the pass ended {took:?} in, before its bound"
    );
    ensure!(
        took < BOUND * 2,
        "the pass took {took:?}: each mirror waited for a bound of its own"
    );
    for mirror in &mirrors {
        mirror.collected("once the bound was reached").await?;
    }
    ensure!(!old.path.exists(), "the evicted mirror is back");
    Ok(())
}

/// A pass that waits collects its mirror once the machine has been quiet for
/// the whole window, long before the bound.
#[tokio::test]
async fn a_due_mirror_is_collected_once_the_window_has_passed_since_the_last_start() -> Result<()> {
    // Long enough that a stall of the machine does not outlast it.
    const WINDOW: Duration = Duration::from_secs(2);
    let root = scratch()?;
    let store = agent(root.path());
    let policy = Policy {
        quiet: WINDOW,
        ..test_policy()
    };
    let starts = Starts::default();
    let mirror = TestMirror::warmed(&store, "widgets").await?;
    mirror.last_collected(ago(DAY * 2)?)?;
    let before = mirror.figures().await?;
    let old = self::mirror(root.path(), "old", ago(HOUR)?).await?;
    let max_bytes = size(&mirror.path) + ROOM;

    let start = starts.begin();
    let began = Instant::now();
    let pass = run_pass(&store, max_bytes, &policy, &starts);
    let watch = async {
        evicted(&old).await?;
        tokio::time::sleep(WINDOW / 2).await;
        mirror
            .untouched(before, "while a runner was being started")
            .await?;
        drop(start);
        // A job picked up part way through the window starts it again.
        tokio::time::sleep(WINDOW / 4).await;
        starts.happened();
        Ok(began.elapsed())
    };
    let (took, last_start) = tokio::try_join!(pass, watch)?;
    ensure!(
        took >= last_start + WINDOW,
        "collected {:?} after a start, inside the window",
        took.saturating_sub(last_start)
    );
    mirror.collected("once it was quiet").await
}

/// A start that comes while the pass is waiting for a mirror's lock is waited
/// out too: with the lock in hand the pass looks again.
#[tokio::test]
async fn a_start_that_comes_while_the_mirror_is_in_use_is_waited_out_too() -> Result<()> {
    let root = scratch()?;
    let store = agent(root.path());
    let (policy, starts) = (test_policy(), Starts::default());
    let mirror = TestMirror::warmed(&store, "widgets").await?;
    mirror.last_collected(ago(DAY * 2)?)?;
    let before = mirror.figures().await?;
    let old = self::mirror(root.path(), "old", ago(HOUR)?).await?;
    let max_bytes = size(&mirror.path) + ROOM;

    let start = starts.begin();
    let pass = run_pass(&store, max_bytes, &policy, &starts);
    let watch = async {
        evicted(&old).await?;
        let access = Arc::clone(&store.locks(&mirror.path).access);
        let reader = access.read_owned().await;
        drop(start);
        // Quiet now, and only the reader is in the way.
        tokio::time::sleep(WINDOW * 3).await;
        let start = starts.begin();
        drop(reader);
        tokio::time::sleep(WINDOW * 2).await;
        mirror
            .untouched(before, "while the second runner was being started")
            .await?;
        ensure!(
            mirror.takes_readers(&store),
            "the pass kept the lock while it waited again"
        );
        drop(start);
        Ok(())
    };
    tokio::try_join!(pass, watch)?;
    mirror.collected("once it was quiet again").await
}

/// A pass never queues for a mirror a job reads: a queued writer would hold up
/// every new fetch of it. One that stays in use past the bound is left for the
/// next pass.
#[tokio::test]
async fn a_mirror_in_use_past_the_bound_is_left_for_the_next_pass_and_takes_new_readers()
-> Result<()> {
    let root = scratch()?;
    let store = agent(root.path());
    let policy = Policy {
        bound: Duration::from_secs(3),
        ..test_policy()
    };
    let starts = Starts::default();
    let mirror = TestMirror::warmed(&store, "widgets").await?;
    mirror.last_collected(ago(DAY * 2)?)?;
    let before = mirror.figures().await?;
    let old = self::mirror(root.path(), "old", ago(HOUR)?).await?;
    let max_bytes = size(&mirror.path) + ROOM;

    let start = starts.begin();
    let mut pass = std::pin::pin!(run_pass(&store, max_bytes, &policy, &starts));
    let reading = async {
        evicted(&old).await?;
        let access = Arc::clone(&store.locks(&mirror.path).access);
        let reader = access.read_owned().await;
        drop(start);
        anyhow::Ok(reader)
    };
    let reader = tokio::select! {
        took = &mut pass => anyhow::bail!("the pass ended before it waited: {took:?}"),
        reader = reading => reader?,
    };
    let new_readers = async {
        loop {
            ensure!(
                mirror.takes_readers(&store),
                "the pass queued for the mirror's lock, so a new fetch would wait"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        took = &mut pass => { took?; }
        failed = new_readers => failed?,
    }
    mirror
        .untouched(before, "while a job read the mirror")
        .await?;

    drop(reader);
    run_pass(&store, max_bytes, &policy, &starts).await?;
    mirror.collected("the next pass, the reader gone").await
}

/// On a machine that is never quiet the bound may fall in the middle of a
/// fetch. The pass tries a little longer instead of leaving the mirror.
#[tokio::test]
async fn a_mirror_in_use_at_the_bound_is_collected_when_it_is_free_soon_after() -> Result<()> {
    const BOUND: Duration = Duration::from_secs(3);
    let root = scratch()?;
    let store = agent(root.path());
    let policy = Policy {
        bound: BOUND,
        lock_timeout: Duration::from_secs(10),
        ..test_policy()
    };
    let starts = Starts::default();
    let mirror = TestMirror::warmed(&store, "widgets").await?;
    mirror.last_collected(ago(DAY * 2)?)?;
    let before = mirror.figures().await?;
    let old = self::mirror(root.path(), "old", ago(HOUR)?).await?;
    let max_bytes = size(&mirror.path) + ROOM;

    // A runner is being started for as long as the pass runs.
    let _start = starts.begin();
    let pass = run_pass(&store, max_bytes, &policy, &starts);
    let watch = async {
        evicted(&old).await?;
        let access = Arc::clone(&store.locks(&mirror.path).access);
        let reader = access.read_owned().await;
        tokio::time::sleep(BOUND * 2).await;
        mirror
            .untouched(before, "while a job read the mirror")
            .await?;
        ensure!(
            mirror.takes_readers(&store),
            "the pass queued for the mirror's lock, so a new fetch would wait"
        );
        drop(reader);
        Ok(())
    };
    tokio::try_join!(pass, watch)?;
    mirror
        .collected("once the fetch at the bound had ended")
        .await
}
