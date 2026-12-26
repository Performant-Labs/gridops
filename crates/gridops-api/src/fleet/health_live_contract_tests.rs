//! Contract tests for #201 (live machine stats and live concerns), written
//! by #197.
//!
//! #201 removes the `#[ignore = "contract: #201"]` markers and makes these
//! pass; it changes nothing else here (`Fleet health guard`). The rules are
//! #201's live-concern table as `docs/design/fleet-health.md` records it:
//! - `host-offline:<host>` critical: a machine with a CPU budget above 0 has
//!   no `host_samples` row in the last 5 minutes; `since` is its last sample;
//! - `start-gate:<host>` warning: `start_health::start_gate` sets it aside;
//! - `disk:<host>` critical or warning: `disk::alarm_for` on the root disk;
//! - `unmatched-jobs` critical: queued jobs no pool can run;
//! - `oldest-queued` critical over 10 min, warning over 5 min;
//! - `uncertain:<host>` warning: the machine has `uncertain` placements.
//!
//! Every test seeds its own database with #197's `testdata` (five machines,
//! each with a fresh sample unless the test says otherwise) and calls
//! `collect_live(db, now)`. Mounted from `fleet/mod.rs` (#197-owned).

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use gridops_core::{
    fleet::failure::PlacementFailureReason,
    fleet_health::{
        Concern, ConcernSubject, JobCategory, Severity, speed_check,
        testdata::{self, JobSeed, PlacementEnd, SampleSeed, SeededFleet},
    },
};
use sqlx::SqlitePool;

use super::health_live::collect_live;

const NOW: i64 = 1_800_000_000_000;
const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const GIB: i64 = 1024 * 1024 * 1024;

struct Seeded {
    db: SqlitePool,
    fleet: SeededFleet,
    directory: tempfile::TempDir,
}

impl Seeded {
    /// The seeded fleet, every machine with a CPU budget reporting a sample
    /// 30 s ago with half its 100 GiB root disk free.
    async fn new() -> Result<Self> {
        let directory_temp = tempfile::Builder::new().prefix("gridops-live-").tempdir()?;
        let db =
            gridops_core::connect_database_path(&directory_temp.path().join("db.sqlite")).await?;
        let fleet = testdata::seed_fleet(&db).await?;
        let seeded = Self {
            db,
            fleet,
            directory: directory_temp,
        };
        for host in &seeded.fleet.hosts {
            if host.cpu_budget_millis > 0 {
                seeded
                    .sample(&host.name, NOW - 30 * SECOND, 50 * GIB)
                    .await?;
            }
        }
        Ok(seeded)
    }

    fn id(&self, name: &str) -> Result<String> {
        Ok(self.fleet.host(name)?.id.clone())
    }

    async fn sample(&self, name: &str, observed_at: i64, disk_free_bytes: i64) -> Result<()> {
        let mut sample = SampleSeed::at(observed_at);
        sample.disk_free_bytes = Some(disk_free_bytes);
        testdata::insert_samples(&self.db, self.fleet.host(name)?, &[sample]).await
    }

    async fn concerns(&self) -> Result<Vec<Concern>> {
        Ok(collect_live(&self.db, NOW).await?.2)
    }

    async fn close(self) -> Result<()> {
        self.db.close().await;
        self.directory.close()?;
        Ok(())
    }
}

fn find<'a>(concerns: &'a [Concern], key: &str) -> Option<&'a Concern> {
    concerns.iter().find(|concern| concern.key == key)
}

fn keys_starting(concerns: &[Concern], prefix: &str) -> Vec<String> {
    concerns
        .iter()
        .filter(|concern| concern.key.starts_with(prefix))
        .map(|concern| concern.key.clone())
        .collect()
}

fn assert_readable(concern: &Concern) {
    assert!(!concern.title.trim().is_empty(), "{concern:?}");
    assert!(!concern.detail.trim().is_empty(), "{concern:?}");
    assert!(
        concern
            .link
            .as_deref()
            .is_some_and(|link| link.starts_with('/')),
        "{concern:?} links somewhere in the app"
    );
}

#[tokio::test]
async fn a_machine_silent_for_6_minutes_is_offline_since_its_last_sample() -> Result<()> {
    let seeded = Seeded::new().await?;
    let host_i = seeded.id("host-i")?;
    let host_j = seeded.id("Host-J")?;
    // host-i's newest sample is 6 minutes old; Host-J's is 4 min 59 s old.
    let last = NOW - 6 * MINUTE;
    sqlx::query("DELETE FROM host_samples WHERE host_id IN (?,?)")
        .bind(&host_i)
        .bind(&host_j)
        .execute(&seeded.db)
        .await?;
    seeded.sample("host-i", last - MINUTE, 50 * GIB).await?;
    seeded.sample("host-i", last, 50 * GIB).await?;
    seeded
        .sample("Host-J", NOW - 5 * MINUTE + SECOND, 50 * GIB)
        .await?;

    let (_, hosts, concerns) = collect_live(&seeded.db, NOW).await?;
    let offline = find(&concerns, &format!("host-offline:{host_i}"))
        .with_context(|| format!("host-i is offline: {concerns:?}"))?;
    assert_eq!(offline.severity, Severity::Critical);
    assert_eq!(offline.since, Some(last), "since is the last sample");
    assert_eq!(offline.subject, ConcernSubject::Host(host_i.clone()));
    assert_readable(offline);
    assert_eq!(
        keys_starting(&concerns, "host-offline:"),
        [format!("host-offline:{host_i}")],
        "Host-J (4 min 59 s) and the budget-0 machine are not offline"
    );
    let stats = |id: &str| hosts.iter().find(|stats| stats.host_id == id);
    let host_i_stats = stats(&host_i).context("host-i has live stats")?;
    assert!(!host_i_stats.online);
    assert_eq!(host_i_stats.last_seen_at, Some(last));
    let host_j_stats = stats(&host_j).context("Host-J has live stats")?;
    assert!(host_j_stats.online);
    seeded.close().await
}

/// #196: a machine someone set aside is no fault, but it stays in view with
/// its last contact, online or not; a quarantined one (the server paused it) is
/// offline like any other.
#[tokio::test]
async fn a_machine_set_aside_on_purpose_is_shown_and_is_no_fault() -> Result<()> {
    let seeded = Seeded::new().await?;
    let host_i = seeded.id("host-i")?;
    let host_j = seeded.id("Host-J")?;
    sqlx::query("DELETE FROM host_samples WHERE host_id=?")
        .bind(&host_i)
        .execute(&seeded.db)
        .await?;
    seeded.sample("host-i", NOW - 60 * MINUTE, 50 * GIB).await?;
    sqlx::query("UPDATE fleet_hosts SET lifecycle_state='draining' WHERE id IN (?,?)")
        .bind(&host_i)
        .bind(&host_j)
        .execute(&seeded.db)
        .await?;
    let concerns = seeded.concerns().await?;
    assert_eq!(keys_starting(&concerns, "host-offline:"), [""; 0]);
    let aside = |id: &str| {
        find(&concerns, &format!("host-set-aside:{id}"))
            .with_context(|| format!("set aside: {concerns:?}"))
    };
    let offline = aside(&host_i)?;
    assert_eq!(offline.severity, Severity::Info);
    assert_eq!(offline.title, "host-i is set aside (drained)");
    assert!(
        offline.detail.ends_with("its last contact was 1 h ago."),
        "{}",
        offline.detail
    );
    assert_readable(offline);
    assert!(aside(&host_j)?.detail.ends_with("It is online."));

    // A drain lets its job finish; silent now, it lost it.
    let job = JobSeed::running(
        1,
        "unit tests",
        Some(&host_j),
        NOW - 3 * MINUTE,
        NOW - 2 * MINUTE,
    );
    testdata::insert_jobs(&seeded.db, &seeded.fleet, &[job]).await?;
    sqlx::query("DELETE FROM host_samples WHERE host_id=?")
        .bind(&host_j)
        .execute(&seeded.db)
        .await?;
    let concerns = seeded.concerns().await?;
    let lost = find(&concerns, &format!("host-set-aside:{host_j}")).context("set aside")?;
    assert_eq!(lost.severity, Severity::Warning);
    assert!(
        lost.detail.ends_with("1 job was still running on it."),
        "{}",
        lost.detail
    );

    sqlx::query(
        "UPDATE fleet_hosts SET lifecycle_state='paused',integrity_state='quarantined' WHERE id=?",
    )
    .bind(&host_i)
    .execute(&seeded.db)
    .await?;
    let concerns = seeded.concerns().await?;
    assert!(find(&concerns, &format!("host-offline:{host_i}")).is_some());
    assert!(find(&concerns, &format!("host-set-aside:{host_i}")).is_none());
    seeded.close().await
}

#[tokio::test]
async fn a_machine_with_no_cpu_budget_never_raises_host_offline() -> Result<()> {
    let seeded = Seeded::new().await?;
    let laptop = seeded.fleet.host("MacBookPro")?;
    assert_eq!(laptop.cpu_budget_millis, 0, "the seeded budget-0 machine");
    let laptop_id = laptop.id.clone();
    // No samples ever, and an old one: neither is a concern for it.
    let concerns = seeded.concerns().await?;
    assert!(find(&concerns, &format!("host-offline:{laptop_id}")).is_none());
    seeded
        .sample("MacBookPro", NOW - 60 * MINUTE, 50 * GIB)
        .await?;
    // The control: host-i (budgeted) silent just as long is offline in the same
    // call, so an empty concern list can't pass this test.
    let host_i = seeded.id("host-i")?;
    sqlx::query("DELETE FROM host_samples WHERE host_id = ?")
        .bind(&host_i)
        .execute(&seeded.db)
        .await?;
    seeded.sample("host-i", NOW - 60 * MINUTE, 50 * GIB).await?;
    let concerns = seeded.concerns().await?;
    assert!(
        find(&concerns, &format!("host-offline:{laptop_id}")).is_none(),
        "{concerns:?}"
    );
    assert!(
        find(&concerns, &format!("host-offline:{host_i}")).is_some(),
        "host-i, budgeted and silent 60 min, is offline: {concerns:?}"
    );
    seeded.close().await
}

#[tokio::test]
async fn three_start_failures_set_the_start_gate_concern_and_two_do_not() -> Result<()> {
    let seeded = Seeded::new().await?;
    let host_e = seeded.fleet.host("host-e")?.clone();
    let host_c = seeded.fleet.host("host-c")?.clone();
    for minutes in [3, 6, 9] {
        testdata::insert_placement_failure(
            &seeded.db,
            &host_e,
            NOW - minutes * MINUTE,
            PlacementFailureReason::StartDeadlineExpired,
            None,
        )
        .await?;
    }
    for minutes in [3, 6] {
        testdata::insert_placement_failure(
            &seeded.db,
            &host_c,
            NOW - minutes * MINUTE,
            PlacementFailureReason::StartDeadlineExpired,
            None,
        )
        .await?;
    }
    let (_, hosts, concerns) = collect_live(&seeded.db, NOW).await?;
    let gate = find(&concerns, &format!("start-gate:{}", host_e.id))
        .with_context(|| format!("host-e is gated: {concerns:?}"))?;
    assert_eq!(gate.severity, Severity::Warning);
    assert_readable(gate);
    assert_eq!(
        keys_starting(&concerns, "start-gate:"),
        [format!("start-gate:{}", host_e.id)],
        "two failures on host-c are not a gate"
    );
    let failures = |id: &str| {
        hosts
            .iter()
            .find(|stats| stats.host_id == id)
            .map(|stats| stats.start_failures_last_hour)
    };
    assert_eq!(failures(&host_e.id), Some(3));
    assert_eq!(failures(&host_c.id), Some(2));
    seeded.close().await
}

#[tokio::test]
async fn the_root_disk_alarm_follows_disk_alarm_for_at_each_threshold() -> Result<()> {
    // Every seeded root disk is 100 GiB: critical below 5 GiB free, warning
    // below 10 GiB (`disk::alarm_for`).
    assert_eq!(testdata::DISK_BYTES, 100 * GIB);
    for (free, expected) in [
        (5 * GIB - 1, Some(Severity::Critical)),
        (5 * GIB, Some(Severity::Warning)),
        (10 * GIB - 1, Some(Severity::Warning)),
        (10 * GIB, None),
    ] {
        let seeded = Seeded::new().await?;
        let host_i = seeded.id("host-i")?;
        seeded.sample("host-i", NOW - 10 * SECOND, free).await?;
        let concerns = seeded.concerns().await?;
        let disk = find(&concerns, &format!("disk:{host_i}"));
        assert_eq!(
            disk.map(|concern| concern.severity),
            expected,
            "{free} bytes free: {concerns:?}"
        );
        if let Some(disk) = disk {
            assert_readable(disk);
        }
        assert_eq!(
            keys_starting(&concerns, "disk:").len(),
            usize::from(expected.is_some()),
            "only host-i's disk is low"
        );
        seeded.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_queued_job_no_pool_can_run_is_an_unmatched_jobs_concern() -> Result<()> {
    let seeded = Seeded::new().await?;
    let queued = JobSeed::queued(1, "unit tests", NOW - 30 * SECOND);
    testdata::insert_jobs(&seeded.db, &seeded.fleet, &[queued]).await?;
    let concerns = seeded.concerns().await?;
    assert!(
        find(&concerns, "unmatched-jobs").is_none(),
        "a job the seeded pool runs is matched: {concerns:?}"
    );

    let mut gpu = JobSeed::queued(2, "train", NOW - 20 * SECOND);
    gpu.labels = vec!["self-hosted".to_owned(), "gpu".to_owned()];
    testdata::insert_jobs(&seeded.db, &seeded.fleet, &[gpu]).await?;
    let (fleet, _, concerns) = collect_live(&seeded.db, NOW).await?;
    let unmatched = find(&concerns, "unmatched-jobs")
        .with_context(|| format!("one unmatched job: {concerns:?}"))?;
    assert_eq!(unmatched.severity, Severity::Critical);
    assert_eq!(unmatched.subject, ConcernSubject::Fleet);
    assert_readable(unmatched);
    assert_eq!(fleet.queued_total, 2);
    seeded.close().await
}

#[tokio::test]
async fn the_oldest_queued_job_warns_over_5_minutes_and_is_critical_over_10() -> Result<()> {
    for (wait, expected) in [
        (5 * MINUTE, None),
        (5 * MINUTE + SECOND, Some(Severity::Warning)),
        (10 * MINUTE, Some(Severity::Warning)),
        (10 * MINUTE + SECOND, Some(Severity::Critical)),
    ] {
        let seeded = Seeded::new().await?;
        let jobs = [
            JobSeed::queued(1, "integration tests", NOW - wait),
            JobSeed::queued(2, "lint", NOW - 10 * SECOND),
        ];
        testdata::insert_jobs(&seeded.db, &seeded.fleet, &jobs).await?;
        let concerns = seeded.concerns().await?;
        let oldest = find(&concerns, "oldest-queued");
        assert_eq!(
            oldest.map(|concern| concern.severity),
            expected,
            "waited {wait} ms: {concerns:?}"
        );
        if let Some(oldest) = oldest {
            assert_readable(oldest);
            assert!(
                oldest.detail.contains("integration tests")
                    && oldest.detail.contains(&seeded.fleet.repository),
                "the detail names the job and the repository: {}",
                oldest.detail
            );
        }
        seeded.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_machine_with_an_uncertain_placement_is_a_warning() -> Result<()> {
    let seeded = Seeded::new().await?;
    let host_e = seeded.id("host-e")?;
    let host_c = seeded.id("host-c")?;
    let mut uncertain = JobSeed::completed(
        1,
        "unit tests",
        Some(&host_e),
        NOW - 9 * MINUTE,
        NOW - 8 * MINUTE,
        NOW - MINUTE,
    );
    uncertain.placement = PlacementEnd::Uncertain;
    let stopped = JobSeed::completed(
        2,
        "unit tests",
        Some(&host_c),
        NOW - 9 * MINUTE,
        NOW - 8 * MINUTE,
        NOW - MINUTE,
    );
    testdata::insert_jobs(&seeded.db, &seeded.fleet, &[uncertain, stopped]).await?;
    let concerns = seeded.concerns().await?;
    let concern = find(&concerns, &format!("uncertain:{host_e}"))
        .with_context(|| format!("host-e has an uncertain placement: {concerns:?}"))?;
    assert_eq!(concern.severity, Severity::Warning);
    assert_readable(concern);
    assert_eq!(
        keys_starting(&concerns, "uncertain:"),
        [format!("uncertain:{host_e}")],
        "a stopped placement is not uncertain"
    );
    seeded.close().await
}

#[tokio::test]
async fn the_running_counts_by_category_add_up_to_the_runners_running_now() -> Result<()> {
    let seeded = Seeded::new().await?;
    let host_i = seeded.id("host-i")?;
    let host_j = seeded.id("Host-J")?;
    let running = |id: i64, name: &str, host: &str, category: Option<JobCategory>| {
        let mut job = JobSeed::running(id, name, Some(host), NOW - 3 * MINUTE, NOW - 2 * MINUTE);
        job.category = category;
        job
    };
    let jobs = [
        running(1, "unit tests", &host_i, Some(JobCategory::Test)),
        running(2, "e2e", &host_i, Some(JobCategory::Test)),
        running(3, "docker image", &host_i, Some(JobCategory::Build)),
        running(4, "misc", &host_j, None),
        running(5, "lint", &host_j, Some(JobCategory::Check)),
        // Finished: its runner is not running anything now.
        JobSeed::completed(
            6,
            "unit tests",
            Some(&host_j),
            NOW - 9 * MINUTE,
            NOW - 8 * MINUTE,
            NOW - MINUTE,
        ),
    ];
    testdata::insert_jobs(&seeded.db, &seeded.fleet, &jobs).await?;
    let busy_runners: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM runners WHERE current_job_id IS NOT NULL")
            .fetch_one(&seeded.db)
            .await?;
    assert_eq!(busy_runners, 5, "the seed: five runners running a job");

    let (fleet, hosts, _) = collect_live(&seeded.db, NOW).await?;
    let by_host = |id: &str| -> BTreeMap<JobCategory, u32> {
        hosts
            .iter()
            .find(|stats| stats.host_id == id)
            .map(|stats| stats.running_by_category.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .collect()
    };
    assert_eq!(
        by_host(&host_i),
        BTreeMap::from([(JobCategory::Test, 2), (JobCategory::Build, 1)])
    );
    assert_eq!(
        by_host(&host_j),
        BTreeMap::from([(JobCategory::Check, 1), (JobCategory::Other, 1)]),
        "NULL is counted as other"
    );
    let per_host: u32 = hosts
        .iter()
        .flat_map(|stats| stats.running_by_category.values())
        .sum();
    let fleet_sum: u32 = fleet.running_by_category.values().sum();
    assert_eq!(i64::from(per_host), busy_runners);
    assert_eq!(fleet_sum, per_host);
    assert_eq!(fleet.running_total, per_host);
    seeded.close().await
}

/// #197 section 7: the contract tests for #201 run on realistic volume, so CI
/// enforces the #179 lock rules on the real reads and not just in
/// instructions.
///
/// The synthetic week is 50,400 finished jobs and a sample every 30 s per
/// machine. On top of it, 7 jobs are running on two machines and 40 are
/// queued; the live read must count exactly those, by category, and finish
/// with no statement over 100 ms, with all the finished jobs behind it.
#[tokio::test]
async fn the_live_read_over_a_week_of_jobs_counts_the_running_and_queued_with_no_slow_statement()
-> Result<()> {
    // Each attempt from a fresh setup and a cold cache: a stall of a
    // loaded runner fails one, work too slow fails all
    // (`speed_check::confirmed`).
    speed_check::confirmed(the_live_read_over_a_week_of_jobs_counts_the_running_and_queued_with_no_slow_statement_attempt).await
}

async fn the_live_read_over_a_week_of_jobs_counts_the_running_and_queued_with_no_slow_statement_attempt()
-> Result<()> {
    let directory_temp = tempfile::Builder::new()
        .prefix("gridops-live-week-")
        .tempdir()?;
    let directory = directory_temp.path().to_path_buf();
    let db = gridops_core::connect_database_path(&directory.join("db.sqlite")).await?;
    let week = testdata::build_week(&db, NOW).await?;
    assert!(week.jobs >= 50_000, "{} jobs", week.jobs);
    let host_i = week.fleet.host("host-i")?.id.clone();
    let host_j = week.fleet.host("Host-J")?.id.clone();

    let mut jobs = Vec::new();
    let mut next_id = 1_000_000;
    let mut running = |name: &str, host: &str, category: Option<JobCategory>| {
        next_id += 1;
        let mut job = JobSeed::running(
            next_id,
            name,
            Some(host),
            NOW - 3 * MINUTE,
            NOW - 2 * MINUTE,
        );
        job.category = category;
        job
    };
    for _ in 0..3 {
        jobs.push(running("unit tests", &host_i, Some(JobCategory::Test)));
    }
    for _ in 0..2 {
        jobs.push(running("docker image", &host_i, Some(JobCategory::Build)));
    }
    jobs.push(running("lint", &host_j, Some(JobCategory::Check)));
    jobs.push(running("misc", &host_j, None));
    // 40 waiting for a runner for under 3 minutes: 20 test, 10 build, 10 uncategorized.
    for index in 0..40_i64 {
        let mut job = JobSeed::queued(
            2_000_000 + index,
            "queued job",
            NOW - MINUTE - index * 1_000,
        );
        job.category = match index % 4 {
            0 | 1 => Some(JobCategory::Test),
            2 => Some(JobCategory::Build),
            _ => None,
        };
        jobs.push(job);
    }
    testdata::insert_jobs(&db, &week.fleet, &jobs).await?;

    let (fleet, hosts, _) = speed_check::check(&db, collect_live(&db, NOW)).await?;

    assert_eq!(
        fleet.running_total, 7,
        "the seeded running jobs, no finished one"
    );
    assert_eq!(
        fleet.running_by_category.values().sum::<u32>(),
        fleet.running_total,
        "the categories add up to the total"
    );
    assert_eq!(fleet.queued_total, 40);
    assert_eq!(
        fleet.queued_by_category.values().sum::<u32>(),
        fleet.queued_total,
        "NULL is counted as other, so the categories add up to the total"
    );
    let host_i_running: u32 = hosts
        .iter()
        .filter(|stats| stats.host_id == host_i)
        .flat_map(|stats| stats.running_by_category.values())
        .sum();
    assert_eq!(host_i_running, 5, "host-i's five running jobs");
    db.close().await;
    directory_temp.close()?;
    Ok(())
}
