//! GitHub answers the removal of an idle runner with an error, so it stays (#452). It
//! was claimed for the place it would free, and that claim must not keep another idle
//! runner from making room for the run that waits.
//!
//! No time goes by in the database between the passes, so the claim never runs out.

use super::queued_jobs::{BOTH, Full, full, left};
use super::silent_machines::another_run;
use super::*;

/// GitHub answers the removal of each of `runners` with an error, and of no other.
async fn only_fails_for(setup: &Setup, runners: &[&String]) -> Result<()> {
    let mut answers = Vec::new();
    for runner in runners {
        let github: i64 = sqlx::query_scalar("SELECT github_runner_id FROM runners WHERE id=?")
            .bind(runner)
            .fetch_one(&setup.app.database)
            .await?;
        for owner in ["/orgs/octo-org", "/repos/octo-org/app"] {
            answers.push((
                format!("{owner}/actions/runners/{github}"),
                (500, json!({ "message": "It broke" })),
            ));
        }
    }
    let mut removals = setup
        .github_registrations
        .removal_answers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    removals.clear();
    removals.extend(answers);
    Ok(())
}

#[tokio::test]
async fn a_machines_runner_that_stays_does_not_keep_another_from_making_room() -> Result<()> {
    let mut wrong = Vec::new();
    for what in BOTH {
        for failing in 0..2 {
            let (fleet, runners) = full(what, 2).await?;
            let database = &fleet.setup.app.database;
            only_fails_for(&fleet.setup, &[&runners[failing]]).await?;
            another_run(database, 100, 1).await?;
            for _ in 0..4 {
                seen_listening(&fleet.setup).await?;
                fleet.pass().await?;
            }
            let stay = left(database, &runners).await?;
            if stay != [failing] {
                wrong.push(format!(
                    "full {what:?}, GitHub fails about {failing}: {stay:?} stay"
                ));
            }
            fleet.finish().await?;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    Ok(())
}

/// While GitHub fails about both, both stay; one goes as soon as it no longer does.
#[tokio::test]
async fn one_runner_makes_room_once_github_removes_runners_again() -> Result<()> {
    let (fleet, runners) = full(Full::Pool, 2).await?;
    let database = &fleet.setup.app.database;
    only_fails_for(&fleet.setup, &[&runners[0], &runners[1]]).await?;
    another_run(database, 100, 1).await?;
    for _ in 0..4 {
        seen_listening(&fleet.setup).await?;
        fleet.pass().await?;
    }
    assert_eq!(left(database, &runners).await?, [0, 1]);
    only_fails_for(&fleet.setup, &[]).await?;
    for _ in 0..3 {
        seen_listening(&fleet.setup).await?;
        fleet.pass().await?;
    }
    assert_eq!(left(database, &runners).await?.len(), 1);
    fleet.finish().await
}

/// The same on the built-in host, in the very pass GitHub fails in.
#[tokio::test]
async fn a_built_in_runner_that_stays_does_not_keep_another_from_making_room() -> Result<()> {
    for failing in 0..2 {
        let setup = setup(&format!(
            "{} UPDATE runner_pools SET min_count=2,desired_count=2 WHERE id='ci';",
            pool("ci", 2, 9),
        ))
        .await?;
        let database = &setup.app.database;
        switch(database, true).await?;
        pass(&setup).await?;
        let mut runners = Vec::new();
        for registration in setup.github_registrations.accepted().iter() {
            runners.push(row(database, registration).await?.id);
        }
        assert_eq!(runners.len(), 2, "the pool's minimum");
        later(database, PAST_GRACE).await?;
        only_fails_for(&setup, &[&runners[failing]]).await?;
        sql(database, &waiting_run(100, 1, 1)).await?;
        pass(&setup).await?;
        assert_eq!(left(database, &runners).await?, [failing]);
        pass(&setup).await?;
        assert_eq!(registered(&setup), [None, None, Some(100)]);
        setup.finish().await?;
    }
    Ok(())
}
