//! A prepared runner is started as soon as its prepare's result arrives, not
//! on the next reconciler pass (#318, design item 2).
//!
//! On the lossy host a start was issued only on the pass after its prepare's result,
//! about 30 s later. By then the machine's queue held newer prepares, and
//! the start, allowed 30 s, expired before it was delivered. The start now
//! comes from a reconciler worker on its own short schedule (handoff-A
//! finding 3): `fleet::start_worker`, which `main` spawns beside the other
//! workers and which runs `fleet::start_prepared`, the one step that
//! registers every `registering` placement's runner upstream and issues its
//! start. The pass never waits for it.
//!
//! Through the machine of `gitlab_lifecycle_tests::Fleet` serving the GitHub
//! organization pool `pool-gh`, `Setup`'s fake GitHub, and the real
//! database. The tests play the agent.

use std::time::Instant;

use super::*;
use gitlab_lifecycle_tests::Fleet;

/// How soon after its prepare's result a runner's start must be issued: far
/// under the 30 s pass, which the old start waited for.
const START_LATENCY: Duration = Duration::from_secs(5);

async fn placement_state(fleet: &Fleet, placement: &str) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT state FROM workload_placements WHERE id=?")
            .bind(placement)
            .fetch_one(&fleet.setup.app.database)
            .await?,
    )
}

/// The issue's case: the worker runs, a prepare's result arrives, and the
/// start goes out within [`START_LATENCY`] with no reconciler pass run in
/// between. The runner is registered upstream once.
#[tokio::test]
async fn a_prepared_runner_is_started_without_waiting_for_the_next_pass() -> Result<()> {
    let fleet = Fleet::github().await?;
    let github = Arc::clone(&fleet.setup.github_registrations);
    // The pass places the pool's runner and sends its machine the prepare.
    fleet.pass().await?;
    let (_, placement) = fleet.newest().await?;
    assert_eq!(
        placement_state(&fleet, &placement.to_string()).await?,
        "preparing"
    );

    let worker = tokio::spawn(fleet::start_worker(fleet.setup.app.clone()));
    fleet.prepared(placement).await?;
    let prepared = Instant::now();
    let mut started = None;
    // The start command is written before the placement moves to `starting`,
    // so wait for the move: the start is done only when both have happened.
    while prepared.elapsed() < START_LATENCY {
        if placement_state(&fleet, &placement.to_string()).await? == "starting" {
            started = Some(prepared.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    worker.abort();
    let Some(after) = started else {
        bail!(
            "no start was issued within {START_LATENCY:?} of the prepare's result; the placement is {}",
            placement_state(&fleet, &placement.to_string()).await?
        );
    };
    assert_eq!(
        placement_state(&fleet, &placement.to_string()).await?,
        "starting",
        "started {after:?} after the prepare's result"
    );
    assert_eq!(fleet.commands(placement, "start_runner").await?, 1);
    assert_eq!(
        github.asked.load(Ordering::SeqCst),
        1,
        "registered upstream once"
    );
    fleet.finish().await
}

/// Handoff-A finding 3: the start step and a pass that meet on the same
/// prepared placement register its runner once and issue one start. Two
/// registrations would leave an orphan runner upstream and overwrite the
/// runner's `github_runner_id`, and the second start would be refused by its
/// idempotency key. GitHub is slow to answer here, so both would be asking
/// it at the same time if both ran the step.
#[tokio::test]
async fn the_start_step_and_a_pass_register_a_prepared_runner_once() -> Result<()> {
    let fleet = Fleet::github().await?;
    let github = Arc::clone(&fleet.setup.github_registrations);
    fleet.pass().await?;
    let (_, placement) = fleet.newest().await?;
    fleet.prepared(placement).await?;
    assert_eq!(
        placement_state(&fleet, &placement.to_string()).await?,
        "registering"
    );
    github.delay_millis.store(1_000, Ordering::SeqCst);

    let app = &fleet.setup.app;
    let (step, pass) = tokio::join!(fleet::start_prepared(app), fleet::tick(app));
    step?;
    pass?;

    assert_eq!(
        github.asked.load(Ordering::SeqCst),
        1,
        "the runner was registered upstream once"
    );
    assert_eq!(fleet.commands(placement, "start_runner").await?, 1);
    assert_eq!(
        placement_state(&fleet, &placement.to_string()).await?,
        "starting"
    );
    fleet.finish().await
}

/// A prepared placement with its prepare's result in and GitHub refusing every
/// registration, with the start step's first attempt already made.
async fn refused_placement(fleet: &Fleet) -> Result<(gridops_core::fleet::PlacementId, u64)> {
    let github = Arc::clone(&fleet.setup.github_registrations);
    github.conflict.store(true, Ordering::SeqCst);
    fleet.pass().await?;
    let (_, placement) = fleet.newest().await?;
    fleet.prepared(placement).await?;
    fleet::start_prepared(&fleet.setup.app).await?;
    let first = github.asked.load(Ordering::SeqCst);
    assert!(first >= 1, "the first attempt is made at once");
    assert_eq!(
        placement_state(fleet, &placement.to_string()).await?,
        "registering",
        "a refused registration leaves the runner waiting"
    );
    Ok((placement, first))
}

/// Handoff-S finding 1: the start worker runs every second, and a registration
/// GitHub keeps refusing (a missing App permission, a secondary rate limit, a
/// held name, #130) would be asked again on every step for the whole
/// registration window. Within [`fleet::START_RETRY_INTERVAL`] of a refusal
/// the worker's step does not ask again, and the pass, which keeps retrying as
/// before, starts the runner at once when the refusal clears.
#[tokio::test]
async fn a_refused_registration_is_not_asked_again_within_the_retry_interval() -> Result<()> {
    let fleet = Fleet::github().await?;
    let github = Arc::clone(&fleet.setup.github_registrations);
    let (placement, first) = refused_placement(&fleet).await?;

    // Thirty steps stand for thirty seconds of the worker. Without the wait
    // each of them asks GitHub again.
    for _ in 0..30 {
        fleet::start_prepared(&fleet.setup.app).await?;
    }
    // The record of refusals is one process-wide map, and every other test in
    // this process runs the step against its own database, which forgets the
    // placements that database does not hold. So a step of another test can
    // wipe this placement's note and buy it one early retry, which writes the
    // note back. A few of those are noise; thirty are the missing wait.
    let asked = github.asked.load(Ordering::SeqCst);
    assert!(
        asked <= first + 5,
        "GitHub was asked {asked} times in thirty steps after {first} at first: \
         the refusal is asked again within the retry interval"
    );

    github.conflict.store(false, Ordering::SeqCst);
    fleet::tick(&fleet.setup.app).await?;
    assert_eq!(
        placement_state(&fleet, &placement.to_string()).await?,
        "starting",
        "the pass retries without the worker's wait"
    );
    assert_eq!(fleet.commands(placement, "start_runner").await?, 1);
    fleet.finish().await
}

/// The wait ends (the wait itself is the test above, which a step of another
/// test in this process can disturb, so it is not asserted here): once [`fleet::START_RETRY_INTERVAL`] has passed and the
/// refusal has cleared, the worker's own step starts the runner, without a
/// pass.
#[tokio::test]
async fn the_start_step_tries_a_refused_registration_again_after_the_interval() -> Result<()> {
    let fleet = Fleet::github().await?;
    let github = Arc::clone(&fleet.setup.github_registrations);
    let (placement, _) = refused_placement(&fleet).await?;

    github.conflict.store(false, Ordering::SeqCst);
    tokio::time::sleep(fleet::START_RETRY_INTERVAL + Duration::from_millis(500)).await;
    fleet::start_prepared(&fleet.setup.app).await?;
    assert_eq!(
        placement_state(&fleet, &placement.to_string()).await?,
        "starting",
        "the step asked again once the interval had passed"
    );
    assert_eq!(fleet.commands(placement, "start_runner").await?, 1);
    fleet.finish().await
}
